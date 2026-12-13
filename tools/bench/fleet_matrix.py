#!/usr/bin/env python3
"""Fleet benchmark matrix orchestrator (Linux, loopback, stdlib only).

Protocol per case (the server launches an isolated proxy child; both
inherit the same CPU affinity, separate from load generation where possible):

  server:  ``<root>/<variant> server <CASE> <N> <WARMUP> <TICKS> <ROOT>``
           pinned with ``taskset -c`` to the first K affinity CPUs and run
           with ``BEICHEN_TIER2_THREADS=<K>``.  Its stdout must emit, in
           order, ``LISTEN 127.0.0.1:<PORT>``, later ``START`` (all players
           loaded and warmup done, measurement starting), then
           ``RESULT {json}``.  It stays connected until it reads ``DONE``.
  client:  ``<root>/client client <CASE> <N> 127.0.0.1:<PORT>``
           launched immediately after the LISTEN line, pinned to the spare
           CPUs beyond the server's K when any exist, otherwise sharing the
           server's CPUs.  Its stdin receives ``START`` (forwarded the
           moment the server prints START), then ``STOP`` (written
           immediately after the server RESULT line), then ``QUIT``.  Its
           stdout emits ``READY`` (ignored) and one ``{json}`` line.

Both children must exit 0 within 15s of QUIT/DONE; a case is written to
--out only when that holds, so failed samples never mix with successes.
--guard PATH is an external production interlock: if the file exists
before a launch or at any point during a case, the run aborts (children
terminated, exit 2) instead of launching/measuring further.

Loop order is round -> cpus -> cases; variant order alternates every
round (base,new then new,base ...) to cancel order/drift effects.

Exit codes: 0 = all cases succeeded, 1 = at least one case failed,
2 = guard abort or preflight/argument error.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

SCENARIOS = {
    "idle", "walk", "pvp", "uhc", "scatter", "spread", "waves", "stress", "flight",
    "mixed", "mixedwaves", "native", "legacy", "v26_2", "v26_3", "gen", "wasm",
}
DEFAULT_CASES = (
    "idle:100,walk:50,walk:100,walk:200,pvp:50,pvp:100,uhc:100,uhc:200,"
    "scatter:100,stress:50,mixed:100,gen:25,gen:50,wasm:100"
)
LISTEN_TIMEOUT_S = 180.0
CLIENT_RESULT_TIMEOUT_S = 60.0
EXIT_TIMEOUT_S = 15.0
TERM_GRACE_S = 3.0
LOG_CAP_BYTES = 1_000_000
MAX_LINE_BYTES = 1 << 20
TAIL_BYTES = 16_384
MAX_PLANNED_CASES = 5_000


class GuardAbort(Exception):
    """The --guard interlock file exists; abort without launching/measuring."""


class CaseFailure(Exception):
    """One case failed; carries the log-tail diagnostics in its message."""


def check_guard(guard: Path | None) -> None:
    if guard is not None and guard.exists():
        raise GuardAbort(f"guard file exists, aborting: {guard}")


# --- argument types (all input bounded here) ---------------------------------

def _bounded_int(name: str, lo: int, hi: int):
    def parse(text: str) -> int:
        try:
            value = int(text, 10)
        except ValueError:
            raise argparse.ArgumentTypeError(f"{name} must be an integer: {text!r}")
        if not lo <= value <= hi:
            raise argparse.ArgumentTypeError(f"{name} must be in [{lo}, {hi}]: {value}")
        return value

    return parse


def parse_cpus(text: str) -> list[int]:
    parts = text.split(",")
    if not 1 <= len(parts) <= 16:
        raise argparse.ArgumentTypeError("--cpus must list 1..16 cpu counts")
    values: list[int] = []
    for part in parts:
        try:
            value = int(part.strip(), 10)
        except ValueError:
            raise argparse.ArgumentTypeError(f"--cpus entry must be an integer: {part!r}")
        if not 1 <= value <= 1024:
            raise argparse.ArgumentTypeError(f"--cpus entry must be in [1, 1024]: {value}")
        values.append(value)
    if len(set(values)) != len(values):
        raise argparse.ArgumentTypeError(f"--cpus entries must be unique: {text!r}")
    return values


def parse_cases(text: str) -> list[tuple[str, int]]:
    parts = [p.strip() for p in text.split(",") if p.strip()]
    if not 1 <= len(parts) <= 200:
        raise argparse.ArgumentTypeError("--cases must list 1..200 scenario:N entries")
    cases: list[tuple[str, int]] = []
    for part in parts:
        scenario, sep, count = part.partition(":")
        if not sep or scenario not in SCENARIOS:
            raise argparse.ArgumentTypeError(
                f"--cases entry must be <scenario>:<N> with scenario in "
                f"{sorted(SCENARIOS)}: {part!r}"
            )
        try:
            n = int(count, 10)
        except ValueError:
            raise argparse.ArgumentTypeError(f"--cases N must be an integer: {part!r}")
        if not 1 <= n <= 200:
            raise argparse.ArgumentTypeError(f"--cases N must be in [1, 200]: {part!r}")
        if scenario == "flight" and n > 8:
            raise argparse.ArgumentTypeError("flight supports at most 8 players")
        if scenario in {"spread", "waves", "mixedwaves"} and n > 100:
            raise argparse.ArgumentTypeError(f"{scenario} supports at most 100 players")
        cases.append((scenario, n))
    if len(set(cases)) != len(cases):
        raise argparse.ArgumentTypeError(f"--cases entries must be unique: {text!r}")
    return cases


def parse_thresholds(text: str) -> list[int]:
    try:
        values = [int(v) for v in text.split(",")]
    except ValueError:
        raise argparse.ArgumentTypeError("thresholds must be integers")
    if not set(values) <= {-1, 256, 2048} or len(set(values)) != len(values):
        raise argparse.ArgumentTypeError("choose unique thresholds from -1,256,2048")
    return values


def parse_variants(text: str) -> list[str]:
    parts = [p.strip() for p in text.split(",") if p.strip()]
    if not 1 <= len(parts) <= 8:
        raise argparse.ArgumentTypeError("--variants must list 1..8 names")
    for part in parts:
        if part in {".", ".."} or not re.fullmatch(r"[A-Za-z0-9._-]+", part):
            raise argparse.ArgumentTypeError(
                f"--variants entry must be a plain directory name under root: {part!r}"
            )
    if len(set(parts)) != len(parts):
        raise argparse.ArgumentTypeError(f"--variants entries must be unique: {text!r}")
    return parts


def parse_root(text: str) -> Path:
    root = Path(text).expanduser().resolve()
    if not root.is_dir():
        raise argparse.ArgumentTypeError(f"root must be an existing directory: {text!r}")
    return root


# --- line streams -------------------------------------------------------------
# One blocking reader thread per child pipe doing raw os.read() into our own
# buffer.  This avoids the classic pitfall of mixing select() with a buffered
# reader (data already read into the buffer makes select report "no data")
# and lets both pipes drain promptly while the server keeps ticking.

class LineStream:
    def __init__(self, stream, log_path: Path) -> None:
        self._stream = stream
        self._log_path = log_path
        self._cond = threading.Condition()
        self._lines: list[str] = []
        self._pos = 0
        self._eof = False
        self._oversize = False
        self._error: OSError | None = None
        self._thread = threading.Thread(target=self._run, daemon=True)

    def start(self) -> None:
        self._thread.start()

    def join(self, timeout: float = 2.0) -> None:
        self._thread.join(timeout=timeout)

    def _run(self) -> None:
        log = None
        logged = 0
        truncated = False
        buf = bytearray()
        try:
            try:
                log = open(self._log_path, "wb")
            except OSError:
                log = None
            fd = self._stream.fileno()
            while True:
                chunk = os.read(fd, 65_536)
                if not chunk:
                    break
                if log is not None and not truncated:
                    room = LOG_CAP_BYTES - logged
                    if len(chunk) <= room:
                        log.write(chunk)
                        logged += len(chunk)
                    else:
                        if room > 0:
                            log.write(chunk[:room])
                        log.write(b"\n...[log truncated]\n")
                        truncated = True
                buf += chunk
                while True:
                    idx = buf.find(b"\n")
                    if idx < 0:
                        break
                    raw = bytes(buf[:idx])
                    del buf[: idx + 1]
                    self._append(raw)
            if buf:
                self._append(bytes(buf))
        except OSError as exc:  # pipe torn down under us during cleanup
            self._error = exc
        finally:
            if log is not None:
                try:
                    log.flush()
                    log.close()
                except OSError:
                    pass
            with self._cond:
                self._eof = True
                self._cond.notify_all()

    def _append(self, raw: bytes) -> None:
        if len(raw) > MAX_LINE_BYTES:
            with self._cond:
                self._oversize = True
                self._lines.append(raw[:MAX_LINE_BYTES].decode("utf-8", "replace"))
                self._cond.notify_all()
            return
        line = raw.decode("utf-8", "replace").rstrip("\r")
        with self._cond:
            self._lines.append(line)
            self._cond.notify_all()

    def wait_for(
        self,
        matcher,
        timeout_s: float,
        guard: Path | None,
        watched: tuple[tuple[subprocess.Popen, str], ...] = (),
        what: str = "line",
    ) -> str:
        """Return the next line satisfying matcher, skipping (logged) others."""
        check_guard(guard)
        deadline = time.monotonic() + timeout_s
        while True:
            with self._cond:
                while self._pos < len(self._lines):
                    line = self._lines[self._pos]
                    self._pos += 1
                    if matcher(line):
                        return line
                if self._oversize:
                    raise CaseFailure(f"oversize line (> {MAX_LINE_BYTES} bytes) while waiting for {what}")
                if self._eof:
                    detail = f" ({self._error})" if self._error else ""
                    raise CaseFailure(f"EOF while waiting for {what}{detail}")
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise CaseFailure(f"timeout ({timeout_s:.0f}s) waiting for {what}")
                self._cond.wait(timeout=min(0.2, remaining))
            check_guard(guard)
            for proc, label in watched:
                rc = proc.poll()
                if rc is not None:
                    raise CaseFailure(f"{label} exited rc={rc} while waiting for {what}")


def _is_result_line(line: str) -> bool:
    text = line.strip()
    return text == "RESULT" or text.startswith("RESULT ") or text.startswith("RESULT\t")


def _json_object(line: str) -> dict | None:
    text = line.strip()
    if not text.startswith("{"):
        return None
    try:
        value = json.loads(text)
    except ValueError:
        return None
    return value if isinstance(value, dict) else None


# --- host metrics -------------------------------------------------------------

def _proc_stat_cpu() -> dict[str, int] | None:
    try:
        first = Path("/proc/stat").read_text().splitlines()[0]
    except (OSError, IndexError):
        return None
    parts = first.split()
    if not parts or parts[0] != "cpu" or len(parts) < 9:
        return None
    names = ("user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal")
    try:
        return {name: int(parts[i + 1]) for i, name in enumerate(names)}
    except ValueError:
        return None


def _cgroup_cpu_stat(cgroup_dir: Path) -> dict[str, int] | None:
    try:
        lines = (cgroup_dir / "cpu.stat").read_text().splitlines()
    except OSError:
        return None
    stats: dict[str, int] = {}
    for line in lines:
        key, _, value = line.partition(" ")
        try:
            stats[key.strip()] = int(value.strip())
        except ValueError:
            continue
    return stats or None


def _server_cgroup_dir(pid: int) -> Path | None:
    try:
        lines = Path(f"/proc/{pid}/cgroup").read_text().splitlines()
    except OSError:
        return None
    for line in lines:
        fields = line.split(":")
        if len(fields) == 3 and fields[1] == "":  # cgroup v2 unified hierarchy
            return Path("/sys/fs/cgroup") / fields[2].lstrip("/")
    return None


def _host_snapshot(server_cgroup: Path | None) -> dict:
    return {
        "proc": _proc_stat_cpu(),
        "root_cgroup": _cgroup_cpu_stat(Path("/sys/fs/cgroup")),
        "server_cgroup": _cgroup_cpu_stat(server_cgroup) if server_cgroup else None,
    }


def _delta(before: dict[str, int] | None, after: dict[str, int] | None, keys) -> dict[str, int] | None:
    if before is None or after is None:
        return None
    return {k: after.get(k, 0) - before.get(k, 0) for k in keys}


def _host_deltas(before: dict, after: dict) -> dict:
    cpu_delta = _delta(before["proc"], after["proc"],
                       ("user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal"))
    throttle_keys = ("nr_throttled", "throttled_usec", "nr_periods")
    return {
        "steal_delta": cpu_delta["steal"] if cpu_delta else None,
        "cpu_delta": cpu_delta,
        "cgroup_throttling_root": _delta(before["root_cgroup"], after["root_cgroup"], throttle_keys),
        "cgroup_throttling_server": _delta(before["server_cgroup"], after["server_cgroup"], throttle_keys),
    }


# --- child management (own children / own process groups only) ----------------

def _terminate(procs: list[subprocess.Popen]) -> None:
    alive = [p for p in procs if p.poll() is None]
    for proc in alive:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except (ProcessLookupError, PermissionError, OSError):
            try:
                proc.terminate()
            except OSError:
                pass
    deadline = time.monotonic() + TERM_GRACE_S
    while time.monotonic() < deadline and any(p.poll() is None for p in alive):
        time.sleep(0.05)
    for proc in alive:
        if proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError, OSError):
                try:
                    proc.kill()
                except OSError:
                    pass
    for proc in procs:
        try:
            proc.wait(timeout=5)
        except (subprocess.TimeoutExpired, OSError):
            pass


def _close_stdin(proc: subprocess.Popen) -> None:
    try:
        if proc.stdin is not None:
            proc.stdin.close()
    except (BrokenPipeError, OSError, ValueError):
        pass


def _tail(log_path: Path) -> str:
    try:
        data = log_path.read_bytes()[-TAIL_BYTES:]
    except OSError:
        return "<log unavailable>"
    lines = data.decode("utf-8", "replace").splitlines()
    return "\n".join(lines[-50:]) if lines else "<log empty>"


def _write_line(proc: subprocess.Popen, payload: bytes, label: str) -> None:
    try:
        proc.stdin.write(payload + b"\n")
        proc.stdin.flush()
    except (BrokenPipeError, OSError, ValueError) as exc:
        raise CaseFailure(f"failed writing to {label} stdin: {exc}") from exc


def _pin(cpus: list[int]) -> list[str]:
    return ["taskset", "-c", ",".join(str(c) for c in cpus)] if cpus else []


# --- one case -----------------------------------------------------------------

def run_case(
    *,
    root: Path,
    variant: str,
    threshold: int,
    scenario: str,
    n: int,
    k: int,
    ticks: int,
    warmup: int,
    round_no: int,
    guard: Path | None,
    affinity: list[int],
) -> dict:
    """Run one (variant, k, case); return its record or raise CaseFailure/GuardAbort."""
    server_cpus = affinity[:k]
    client_cpus = affinity[k:] if len(affinity) > k else affinity[:k]
    start_timeout = max(180.0, warmup / 20.0 + 120.0)
    result_timeout = max(120.0, ticks / 20.0 * 4.0 + 60.0)
    started_wall = time.time()
    started_mono = time.monotonic()
    procs: list[subprocess.Popen] = []
    streams: list[LineStream] = []
    server: subprocess.Popen | None = None
    client: subprocess.Popen | None = None

    def launch(argv: list[str], log_name: str, tmp: Path, env=None):
        proc = subprocess.Popen(
            argv,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            bufsize=0,
            start_new_session=True,
            env=env,
        )
        stream = LineStream(proc.stdout, tmp / log_name)
        stream.start()
        procs.append(proc)
        streams.append(stream)
        return proc, stream

    def cleanup() -> None:
        _terminate(procs)
        for stream in streams:
            stream.join()
        for proc in procs:
            _close_stdin(proc)

    def diag(tmp: Path, message: str) -> str:
        cleanup()
        rcs = ", ".join(f"{p.args[0] if p.args else '?'} rc={p.poll()}" for p in procs) or "no child launched"
        srv = _tail(tmp / "server.log") if server is not None else "<not launched>"
        cli = _tail(tmp / "client.log") if client is not None else "<not launched>"
        return f"{message} [{rcs}]\n--- server log tail ---\n{srv}\n--- client log tail ---\n{cli}"

    with tempfile.TemporaryDirectory(prefix="fleet-case-") as tmp_name:
        tmp = Path(tmp_name)
        try:
            check_guard(guard)
            env = dict(os.environ)
            env["BEICHEN_TIER2_THREADS"] = str(k)
            env["BEICHEN_FLEET_THRESHOLD"] = str(threshold)
            server_argv = (
                _pin(server_cpus)
                + [str(root / variant), "server", scenario, str(n), str(warmup), str(ticks), str(root)]
            )
            server, server_stream = launch(server_argv, "server.log", tmp, env=env)
            server_cgroup = _server_cgroup_dir(server.pid)

            listen = server_stream.wait_for(
                lambda l: l.strip().startswith("LISTEN "), LISTEN_TIMEOUT_S, guard, what="server LISTEN"
            )
            parts = listen.strip().split()
            if len(parts) != 2:
                raise CaseFailure(f"malformed LISTEN line: {listen!r}")
            addr = parts[1]
            host, sep, port_text = addr.rpartition(":")
            if not sep or host != "127.0.0.1" or not port_text.isdigit() or not 1 <= int(port_text) <= 65535:
                raise CaseFailure(f"LISTEN address must be 127.0.0.1:<port>, got {addr!r}")

            check_guard(guard)
            client_argv = (
                _pin(client_cpus)
                + [str(root / "client"), "client", scenario, str(n), addr]
            )
            client, client_stream = launch(client_argv, "client.log", tmp)

            server_stream.wait_for(
                lambda l: l.strip() == "START",
                start_timeout,
                guard,
                watched=((client, "client"),),
                what="server START",
            )
            snap_before = _host_snapshot(server_cgroup)
            _write_line(client, b"START", "client")

            # Profiled runs split deadline records out of the bounded RESULT
            # line. The slot sum includes multi-period stalls and wakeup lag.
            misses = []

            def server_result(line: str) -> bool:
                if line.startswith("MISS "):
                    if len(misses) >= ticks:
                        raise CaseFailure("more missed ticks than measured ticks")
                    misses.append(json.loads(line[5:]))
                return _is_result_line(line)

            result_line = server_stream.wait_for(
                server_result,
                result_timeout,
                guard,
                watched=((client, "client"),),
                what="server RESULT",
            )
            payload = result_line.strip()[len("RESULT"):].strip()
            try:
                server_metrics = json.loads(payload) if payload else None
            except ValueError as exc:
                raise CaseFailure(f"server RESULT is not valid JSON: {exc}") from exc
            if not isinstance(server_metrics, dict):
                raise CaseFailure(f"server RESULT must be a JSON object: {payload!r}")
            if "miss_phases" in server_metrics:
                if sum(row["slots"] for row in misses) != server_metrics["missed_slots"]:
                    raise CaseFailure("incomplete deadline trace")
                server_metrics["missed_ticks"] = misses
            if server_metrics.get("backend_threshold") != threshold or server_metrics.get("players") != n:
                raise CaseFailure("server reported a different compression threshold or player count")
            # Immediately forward STOP; the server stays connected until DONE.
            _write_line(client, b"STOP", "client")
            snap_after = _host_snapshot(server_cgroup)

            client_line = client_stream.wait_for(
                lambda l: _json_object(l) is not None,
                CLIENT_RESULT_TIMEOUT_S,
                guard,
                what="client result JSON",
            )
            client_metrics = _json_object(client_line)
            assert client_metrics is not None  # matcher guaranteed this
            if client_metrics.get("players") != n or not client_metrics.get("rtt_samples") or client_metrics.get("errors"):
                raise CaseFailure(f"client measurement incomplete: {client_metrics}")
            if scenario == "flight":
                flight = client_metrics["flight"]
                if len(flight["bots"]) != n or any(
                    bot["phase"] != "hold" or bot["moves_sent"] != 2 * flight["legs_ticks"]
                    for bot in flight["bots"]
                ):
                    raise CaseFailure(f"incomplete flight: {flight}")

            # Keep the proxy alive until all bots have consumed QUIT. Closing
            # it earlier races an EOF against a perfectly healthy bot window.
            deadline = time.monotonic() + EXIT_TIMEOUT_S
            for child, command, role in ((client, b"QUIT", "client"), (server, b"DONE", "server")):
                _write_line(child, command, role)
                while child.poll() is None:
                    check_guard(guard)
                    if time.monotonic() >= deadline:
                        raise CaseFailure(f"{role} did not stop after {command.decode()}")
                    time.sleep(0.025)
                if child.returncode != 0:
                    raise CaseFailure(f"{role} exited with rc={child.returncode}")

            return {
                "round": round_no + 1,
                "variant": variant,
                "backend_threshold": threshold,
                "scenario": scenario,
                "case": f"{scenario}:{n}",
                "n": n,
                "cpus": k,
                "server_cpus": server_cpus,
                "client_cpus": client_cpus,
                "ticks": ticks,
                "warmup": warmup,
                "guard": str(guard) if guard else None,
                "started_at_unix": round(started_wall, 3),
                "wall_s": round(time.monotonic() - started_mono, 6),
                "server": server_metrics,
                "client": client_metrics,
                "host": _host_deltas(snap_before, snap_after),
            }
        except GuardAbort as exc:
            raise GuardAbort(diag(tmp, str(exc))) from exc
        except CaseFailure as exc:
            raise CaseFailure(diag(tmp, str(exc))) from exc
        except Exception as exc:  # launch/OS errors must not lose their diagnostics
            raise CaseFailure(diag(tmp, f"unexpected {type(exc).__name__}: {exc}")) from exc
        finally:
            cleanup()


# --- CLI ----------------------------------------------------------------------

def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Run the fleet benchmark matrix: for each round, cpu count and scenario, "
            "launch <root>/<variant> (server) and <root>/client (client) on loopback, "
            "forward START/STOP, and append one JSONL record per successful case to --out."
        ),
        epilog=(
            "example: fleet_matrix.py ./bench-root --ticks 120 --warmup 40 --rounds 2 "
            "--cpus 1,2,4,6 --cases walk:50,uhc:100 --variants base,new "
            "--out results.jsonl --guard /run/production.lock"
        ),
    )
    parser.add_argument(
        "root", type=parse_root,
        help="directory containing <variant> server executables and the 'client' executable",
    )
    parser.add_argument(
        "--ticks", type=_bounded_int("--ticks", 1, 100_000), default=120,
        help="measurement ticks passed to the server (default: 120)",
    )
    parser.add_argument(
        "--warmup", type=_bounded_int("--warmup", 0, 10_000), default=40,
        help="warmup ticks the server runs before printing START (default: 40)",
    )
    parser.add_argument(
        "--rounds", type=_bounded_int("--rounds", 1, 50), default=2,
        help="matrix repetitions; variant order alternates each round (default: 2)",
    )
    parser.add_argument(
        "--out", type=Path, default=Path("fleet_matrix.jsonl"),
        help="JSONL results file, appended one record per successful case (default: fleet_matrix.jsonl)",
    )
    parser.add_argument(
        "--cpus", type=parse_cpus, default=None,
        help="comma-separated server CPU counts K, server pinned to the first K "
             "affinity CPUs with BEICHEN_TIER2_THREADS=K (default: 1,2,4,6)",
    )
    parser.add_argument(
        "--cases", type=parse_cases, default=None,
        help=f"comma-separated scenario:N list, choose from {sorted(SCENARIOS)} (default: {DEFAULT_CASES})",
    )
    parser.add_argument(
        "--backend-thresholds", type=parse_thresholds, default=[256],
        help="server-wide thresholds, e.g. --backend-thresholds=256,-1,2048; clients always use 256",
    )
    parser.add_argument(
        "--variants", type=parse_variants, default=None,
        help="comma-separated server executable names under root, run alternately "
             "per round (default: base,new)",
    )
    parser.add_argument(
        "--guard", type=Path, default=None,
        help="production interlock file: if it exists before or during a case, "
             "abort the run (exit 2) without launching/measuring further",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    cpus = args.cpus if args.cpus is not None else parse_cpus("1,2,4,6")
    cases = args.cases if args.cases is not None else parse_cases(DEFAULT_CASES)
    variants = args.variants if args.variants is not None else parse_variants("base,new")
    guard: Path | None = args.guard

    try:
        affinity = sorted(os.sched_getaffinity(0))
    except (AttributeError, OSError):
        print("error: os.sched_getaffinity unavailable; this orchestrator is Linux-only", file=sys.stderr)
        return 2
    if not affinity:
        print("error: empty CPU affinity set", file=sys.stderr)
        return 2
    if shutil.which("taskset") is None:
        print("error: taskset not found on PATH (install util-linux)", file=sys.stderr)
        return 2
    for k in cpus:
        if k > len(affinity):
            print(f"error: --cpus {k} exceeds available affinity CPUs ({len(affinity)}: {affinity})",
                  file=sys.stderr)
            return 2
    for variant in variants:
        exe = args.root / variant
        if not exe.is_file() or not os.access(exe, os.X_OK):
            print(f"error: server executable missing or not executable: {exe}", file=sys.stderr)
            return 2
    client_exe = args.root / "client"
    if not client_exe.is_file() or not os.access(client_exe, os.X_OK):
        print(f"error: client executable missing or not executable: {client_exe}", file=sys.stderr)
        return 2

    arms = [(v, t) for t in args.backend_thresholds for v in variants]
    planned = len(arms) * len(cpus) * len(cases) * args.rounds
    if planned > MAX_PLANNED_CASES:
        print(f"error: planned cases {planned} exceeds bound {MAX_PLANNED_CASES}", file=sys.stderr)
        return 2

    try:
        args.out.parent.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        print(f"error: cannot create --out directory: {exc}", file=sys.stderr)
        return 2

    failures = 0
    successes = 0
    try:
        out_fh = open(args.out, "a", encoding="utf-8")
    except OSError as exc:
        print(f"error: cannot open --out {args.out}: {exc}", file=sys.stderr)
        return 2

    try:
        check_guard(guard)
        for round_no in range(args.rounds):
            # Rotate pairs of rounds too, so a third arm isn't always tested in the middle.
            offset = (round_no // 2) % len(arms)
            order = arms[offset:] + arms[:offset]
            if round_no % 2:
                order.reverse()
            for k in cpus:
                for scenario, n in cases:
                    for variant, threshold in order:
                        check_guard(guard)
                        try:
                            record = run_case(
                                root=args.root,
                                variant=variant,
                                threshold=threshold,
                                scenario=scenario,
                                n=n,
                                k=k,
                                ticks=args.ticks,
                                warmup=args.warmup,
                                round_no=round_no,
                                guard=guard,
                                affinity=affinity,
                            )
                        except GuardAbort as exc:
                            print(json.dumps({
                                "error": "guard_abort",
                                "variant": variant,
                                "backend_threshold": threshold,
                                "case": f"{scenario}:{n}",
                                "cpus": k,
                                "round": round_no + 1,
                                "diagnostic": str(exc),
                            }), file=sys.stderr, flush=True)
                            return 2
                        except CaseFailure as exc:
                            failures += 1
                            print(json.dumps({
                                "error": "case_failed",
                                "variant": variant,
                                "backend_threshold": threshold,
                                "case": f"{scenario}:{n}",
                                "cpus": k,
                                "round": round_no + 1,
                                "diagnostic": str(exc),
                            }), file=sys.stderr, flush=True)
                            continue
                        line = json.dumps(record, separators=(",", ":"), sort_keys=True)
                        out_fh.write(line + "\n")
                        out_fh.flush()
                        try:
                            os.fsync(out_fh.fileno())
                        except OSError:
                            pass
                        successes += 1
                        print(line, flush=True)
    except GuardAbort as exc:
        print(json.dumps({"error": "guard_abort", "diagnostic": str(exc)}), file=sys.stderr, flush=True)
        return 2
    except KeyboardInterrupt:
        print("error: interrupted; children of the current case were terminated", file=sys.stderr)
        return 130
    finally:
        out_fh.close()

    print(json.dumps({
        "done": True, "successes": successes, "failures": failures, "planned": planned,
    }), flush=True)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
