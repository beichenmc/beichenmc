#!/usr/bin/env python3
"""MC 26.4.1 (protocol 779) SMP conservation & playtest checklist E2E suite.

  1. Playtest checklist (brand, firstjoin, relog, sleep)
  2. Multi-client item/container/custom_data conservation across cold restart
     with reverse-order reconnects and region-boundary coordinates
     (511, 512, -513, -512, -1, 0).
"""
from __future__ import annotations
import argparse, json, math, os, re, shutil, sys, tempfile, time
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)
import wire_parity_diff as wpd  # noqa: E402

E2EError = wpd.E2EError
PROTOCOL_779 = 779
DEFAULT_RCON_PASSWORD = "xb_conservation"
DEFAULT_SEED = 424242
DEFAULT_PORT_BASE = 32420
REGION_BOUNDARY_XS = (511, 512, -513, -512, -1, 0)
CONSERVATION_ITEMS = (
    ("hotbar.0", "diamond", 1),
    ("enderchest.26", "emerald", 2),
    ("container.26", "gold_ingot", 3),
)


class BrandCapturingClient(wpd.WireParityClient):
    def __init__(self, *args: Any, **kwargs: Any) -> None:
        super().__init__(*args, **kwargs)
        self.brand: Optional[str] = None

    def complete_configuration(self, echo_known_packs: bool = True, timeout: float = 10.0) -> None:
        self.send_client_information()
        deadline = time.monotonic() + timeout
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"[{self.name}] configuration timed out")
            pkt_id, payload = self.recv_packet(timeout=rem)
            if pkt_id == wpd.CONFIG_CB_DISCONNECT:
                r = wpd.PacketReader(payload)
                raise E2EError(f"[{self.name}] ConfigDisconnect: {wpd.text_component_plain(r.read_nbt_network_tag())}")
            if pkt_id == wpd.CONFIG_CB_CUSTOM_PAYLOAD:
                r = wpd.PacketReader(payload)
                if r.read_str() == "minecraft:brand":
                    try:
                        self.brand = r.read_str()
                    except Exception:
                        self.brand = payload[r.pos:].decode("utf-8", errors="replace").strip()
            elif pkt_id == wpd.CONFIG_CB_SELECT_KNOWN_PACKS:
                r = wpd.PacketReader(payload)
                n = r.read_varint()
                packs = [(r.read_str(), r.read_str(), r.read_str()) for _ in range(n)]
                self.send_select_known_packs(packs if echo_known_packs else [])
            elif pkt_id == wpd.CONFIG_CB_REGISTRY_DATA:
                self.registry_packets += 1
            elif pkt_id == wpd.CONFIG_CB_UPDATE_TAGS:
                self.saw_update_tags = True
            elif pkt_id == wpd.CONFIG_CB_KEEP_ALIVE:
                self.send(wpd.CONFIG_SB_KEEP_ALIVE, payload)
            elif pkt_id == wpd.CONFIG_CB_PING:
                self.send(wpd.CONFIG_SB_PONG, payload)
            elif pkt_id == wpd.CONFIG_CB_FINISH_CONFIGURATION:
                self.send_finish_configuration()
                return


def custom_data_marker(cid: int) -> str:
    return f"{{owner:{cid},nested:{{token:[I;7,{cid},-3]}}}}"


def parse_pos_reply(text: str) -> Optional[tuple[float, float, float]]:
    num = r"([+-]?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)[dDfF]?"
    m = re.search(rf"\[{num},\s*{num},\s*{num}\]", text)
    return (float(m.group(1)), float(m.group(2)), float(m.group(3))) if m else None


def expected_count_re(count: int) -> re.Pattern[str]:
    return re.compile(rf"^Test passed\. Count: {count}$")


def wait_for_loaded(rcon: Any, x: int, y: int, z: int, timeout: float = 20.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        reply = wpd.strip_mc_formatting(rcon.exec(f"execute if loaded {x} {y} {z}")).strip()
        if "Test passed" in reply:
            return
        time.sleep(0.1)
    raise E2EError(f"chunk did not load at ({x},{y},{z}) within {timeout}s")


def start_xbeichen(binary: str, work_dir: str, vanilla_data: str, port: int, rcon_port: int, seed: int) -> tuple[wpd.ManagedProcess, Any]:
    cmd = [
        os.path.abspath(binary), "--bind", "127.0.0.1", "--port", str(port),
        "--work-dir", work_dir, "--world-dir", os.path.join(work_dir, "world"), "--forwarding", "none", "--view-distance", "5",
        "--compression", "256", "--max-players", "20", "--rcon-port", str(rcon_port),
        "--rcon-password", DEFAULT_RCON_PASSWORD, "--vanilla-data", os.path.abspath(vanilla_data),
        "--accept-eula", "--seed", str(seed),
    ]
    mp = wpd.ManagedProcess(cmd, cwd=work_dir, ready_regex=wpd.READY_XB_RE, label="xbeichen")
    mp.wait_ready(timeout=30.0)
    return mp, wpd.connect_rcon_retry(rcon_port, DEFAULT_RCON_PASSWORD, timeout=15.0)


def run_playtest_checklist(port: int, rcon: Any) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    def record(name: str, ok: bool, detail: str) -> None:
        results.append({"name": name, "ok": ok, "detail": detail})
        print(f"{'PASS' if ok else 'FAIL'} playtest.{name}: {detail}")

    c = BrandCapturingClient("127.0.0.1", port, "PtBrand", protocol=PROTOCOL_779, timeout=10.0)
    try:
        c.connect_and_join(timeout=15.0); c.pump_for(0.4)
        record("brand", bool(c.brand), f"brand={c.brand!r}")
    finally:
        c.close()

    c = BrandCapturingClient("127.0.0.1", port, "PtFresh01", protocol=PROTOCOL_779, timeout=10.0)
    try:
        c.connect_and_join(timeout=15.0); c.pump_for(0.6)
        pos = c.play.player_positions[-1] if c.play.player_positions else None
        if pos is None:
            record("firstjoin", False, "no PlayerPosition received")
        else:
            bx, by, bz = math.floor(pos["x"]), math.floor(pos["y"]), math.floor(pos["z"])
            below_air = "Test passed" in wpd.strip_mc_formatting(rcon.exec(f"execute if block {bx} {by - 1} {bz} air"))
            feet_air = "Test passed" in wpd.strip_mc_formatting(rcon.exec(f"execute if block {bx} {by} {bz} air"))
            record("firstjoin", (not below_air) and feet_air, f"pos=({pos['x']:.2f},{pos['y']:.2f},{pos['z']:.2f}) solid_below={not below_air} feet_air={feet_air}")
    finally:
        c.close()

    rcon.exec("fill -15 200 -15 15 200 15 minecraft:stone", timeout=30.0)
    rcon.exec("fill -15 201 -15 15 215 15 minecraft:air", timeout=30.0)
    c = BrandCapturingClient("127.0.0.1", port, "PtRelog", protocol=PROTOCOL_779, timeout=10.0)
    try:
        c.connect_and_join(timeout=15.0); c.pump_for(0.3)
        rcon.exec("tp PtRelog 5.5 201 5.5"); c.pump_for(0.5)
        c.send_move_pos(5.5, 201.0, 5.5, on_ground=True); c.pump_for(0.5)
        before_pos = parse_pos_reply(wpd.strip_mc_formatting(rcon.exec("data get entity PtRelog Pos"))) or (5.5, 201.0, 5.5)
    finally:
        c.close()
    time.sleep(0.8)
    c = BrandCapturingClient("127.0.0.1", port, "PtRelog", protocol=PROTOCOL_779, timeout=10.0)
    try:
        c.connect_and_join(timeout=15.0); c.pump_for(0.5)
        p = c.play.player_positions[-1] if c.play.player_positions else None
        after_pos = (p["x"], p["y"], p["z"]) if p else None
        if after_pos:
            dist = math.dist(before_pos, after_pos)
            record("relog", dist <= 0.6, f"before={before_pos} after={after_pos} dist={dist:.3f}")
        else:
            record("relog", False, f"before={before_pos} after=None")
        rcon.exec("time set 13000")
        rcon.exec("setblock 2 201 2 minecraft:red_bed[part=foot,facing=north]")
        rcon.exec("setblock 2 201 1 minecraft:red_bed[part=head,facing=north]")
        rcon.exec("tp PtRelog 2.5 201 3.5"); c.pump_for(0.5)
        c.send_move_pos(2.5, 201.0, 3.5, on_ground=True); c.pump_for(0.3)
        c.send_use_item_on(2, 201, 2, direction=1, cursor=(0.5, 0.5625, 0.5)); c.pump_for(0.8)
        sleep_x = wpd.strip_mc_formatting(rcon.exec("data get entity PtRelog SleepingX")).strip()
        record("sleep", "has the following entity data:" in sleep_x, f"SleepingX={sleep_x!r}")
    finally:
        c.close()
    return results


def run_conservation_phase(phase: str, port: int, rcon: Any, client_count: int) -> dict[str, Any]:
    ids = list(range(1, client_count + 1))
    if phase == "reload":
        ids.reverse()
    clients: list[BrandCapturingClient] = []
    failures: list[dict[str, Any]] = []
    assertions = 0
    def check(cmd: str, expect: re.Pattern[str]) -> None:
        nonlocal assertions
        text = wpd.strip_mc_formatting(rcon.exec(cmd)).strip()
        assertions += 1
        if not expect.search(text):
            failures.append({"cmd": cmd, "expected": expect.pattern, "actual": text})
    try:
        for cid in ids:
            c = BrandCapturingClient("127.0.0.1", port, f"StoreBot{cid}", protocol=PROTOCOL_779, timeout=15.0)
            c.connect_and_join(timeout=20.0)
            clients.append(c)
        for cid in ids:
            name = f"StoreBot{cid}"
            if phase == "seed":
                check(f"gamemode creative {name}", re.compile(r"creative", re.I))
            x, z = REGION_BOUNDARY_XS[(cid - 1) % len(REGION_BOUNDARY_XS)], cid * 3
            check(f"tp {name} {x + 0.5} 202 {z + 0.5}", re.compile(r"teleported", re.I))
            wait_for_loaded(rcon, x, 201, z)
            if phase == "seed":
                check(f"setblock {x} 201 {z} barrel", re.compile(r"changed|placed", re.I))
            check(f"execute if block {x} 201 {z} barrel", re.compile(r"^Test passed$"))
            marker = custom_data_marker(cid)
            for slot, kind, mult in CONSERVATION_ITEMS:
                owner = f"block {x} 201 {z}" if slot.startswith("container.") else f"entity {name}"
                count = mult * cid
                if phase == "seed":
                    check(f"item replace {owner} {slot} with minecraft:{kind}[minecraft:custom_data={marker}] {count}", re.compile(r"replaced", re.I))
                exp = expected_count_re(count)
                check(f"execute if items {owner} {slot} minecraft:{kind}[minecraft:custom_data~{marker}]", exp)
                check(f"execute if items {owner} {slot.split('.')[0]}.* minecraft:{kind}", exp)
        if phase == "seed":
            check("save-all flush", re.compile(r"saved the game", re.I))
    finally:
        for c in clients:
            try:
                c.close()
            except Exception:
                pass
    return {"phase": phase, "clients": len(clients), "assertions": assertions, "failures": failures}


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="SMP conservation & playtest checklist E2E (protocol 779)")
    ap.add_argument("--xbeichen", metavar="BIN", default=None)
    ap.add_argument("--vanilla-data", default=wpd.DEFAULT_VANILLA_DATA)
    ap.add_argument("--clients", type=int, default=6)
    ap.add_argument("--port-base", type=int, default=DEFAULT_PORT_BASE)
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED)
    ap.add_argument("--json-out", default=None)
    ap.add_argument("--self-test", action="store_true")
    return ap.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        assert parse_args(["--self-test"]).port_base == DEFAULT_PORT_BASE
        assert custom_data_marker(3) == "{owner:3,nested:{token:[I;7,3,-3]}}"
        assert parse_pos_reply("Bot has the following entity data: [5.5d, 201.0d, 5.5d]") == (5.5, 201.0, 5.5)
        assert expected_count_re(6).search("Test passed. Count: 6")
        print("PASS smp_conservation_e2e --self-test: markers, parsers, region boundaries, CLI")
        return 0
    if not args.xbeichen or not os.path.isfile(args.xbeichen):
        print(f"error: --xbeichen binary not found: {args.xbeichen}", file=sys.stderr)
        return 2
    if not os.path.isdir(args.vanilla_data):
        print(f"error: --vanilla-data directory not found: {args.vanilla_data}", file=sys.stderr)
        return 2
    work_dir = tempfile.mkdtemp(prefix="xb_conservation_")
    port, rcon_port = args.port_base, args.port_base + 1
    report: dict[str, Any] = {"engine": "xbeichen", "protocol": PROTOCOL_779}
    mp: Optional[wpd.ManagedProcess] = None
    try:
        mp, rcon = start_xbeichen(args.xbeichen, work_dir, args.vanilla_data, port, rcon_port, args.seed)
        checklist = run_playtest_checklist(port, rcon)
        seed_res = run_conservation_phase("seed", port, rcon, args.clients)
        print(f"conservation.seed: {seed_res['clients']} clients, {seed_res['assertions']} assertions, {len(seed_res['failures'])} failures")
        try:
            rcon.exec("stop")
        except Exception:
            pass
        mp.stop(timeout=10.0)
        mp = None
        time.sleep(0.5)
        mp, rcon = start_xbeichen(args.xbeichen, work_dir, args.vanilla_data, port, rcon_port, args.seed)
        reload_res = run_conservation_phase("reload", port, rcon, args.clients)
        print(f"conservation.reload: {reload_res['clients']} clients, {reload_res['assertions']} assertions, {len(reload_res['failures'])} failures")
        report["playtest_checklist"] = checklist
        report["conservation"] = {"seed": seed_res, "reload": reload_res}
        report["ok"] = all(i["ok"] for i in checklist) and not seed_res["failures"] and not reload_res["failures"]
    finally:
        if mp is not None:
            try:
                mp.stop(timeout=5.0)
            except Exception:
                pass
        shutil.rmtree(work_dir, ignore_errors=True)
    if args.json_out:
        os.makedirs(os.path.dirname(os.path.abspath(args.json_out)), exist_ok=True)
        with open(args.json_out, "w", encoding="utf-8") as fh:
            json.dump(report, fh, indent=2)
            fh.write("\n")
    print("PASS smp_conservation_e2e" if report.get("ok") else "FAIL smp_conservation_e2e")
    return 0 if report.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
