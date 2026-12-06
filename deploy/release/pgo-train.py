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
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path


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
            return RconClient("127.0.0.1", port, password, timeout=5.0)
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
    ap.add_argument("--tick-seconds", type=float, default=10.0, help="Live tick workload duration in seconds")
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

            # Phase 2: Live tick-loop workload (entities, AI, physics, lighting, commands, saves)
            print(f"[pgo-train] starting live tick workload ({args.tick_seconds:.1f}s)...", flush=True)
            setup_cmds = [
                "forceload add -64 -64 64 64",
                "time set day",
                "weather clear",
                "fill -8 100 -8 8 104 8 minecraft:stone",
                "fill -6 101 -6 6 103 6 minecraft:air",
                "fill -4 101 -4 4 101 4 minecraft:glowstone",
            ]
            for mob in ("zombie", "skeleton", "cow", "sheep", "pig", "chicken", "creeper", "spider"):
                for i in range(4):
                    x = -12 + i * 8
                    setup_cmds.append(f"summon minecraft:{mob} {x} 106 {i * 3 - 4}")

            for c in setup_cmds:
                try:
                    rcon.cmd(c)
                except Exception as e:
                    print(f"[pgo-train] note: cmd '{c}' -> {e}", flush=True)

            t_end = time.monotonic() + args.tick_seconds
            step = 0
            while time.monotonic() < t_end:
                time.sleep(1.5)
                step += 1
                try:
                    if step % 2 == 1:
                        rcon.cmd("tps")
                    else:
                        rcon.cmd("time add 200")
                except Exception:
                    pass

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
        print(f"[pgo-train] server exited rc={rc}", flush=True)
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
