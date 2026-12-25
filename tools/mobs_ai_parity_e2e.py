#!/usr/bin/env python3
"""Live MC 26.4.1 (protocol 779) Mob AI & EAR Parity E2E suite for XBeichen.

Boots a real release `xbeichen` binary on ephemeral loopback TCP + RCON ports,
connects a real protocol-779 TCP client, and verifies all 10 live scenarios:
  1. bees_and_beehives
  2. armadillo_roll_and_brush
  3. frog_tadpole_froglight
  4. sniffer_dig_and_cooldown
  5. creaking_heart_link_freeze_break
  6. copper_golem_oxidize_and_sort
  7. piglin_barter_gold_and_zombify
  8. equine_genetics_and_camel
  9. parrot_cat_wolf_companions
  10. ear_activation_and_farms

Stdlib-only Python 3. Reuses wire_parity_diff & stage8_e2e helpers without modifying them.
"""
from __future__ import annotations

import argparse
import json
import math
import os
import re
import shutil
import socket
import sys
import tempfile
import time
from typing import Any, Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage8_e2e as s8  # noqa: E402
import wire_parity_diff as wpd  # noqa: E402

E2EError = wpd.E2EError
PROTOCOL_779 = 779
DEFAULT_RCON_PASSWORD = "xb_mobs_parity"
DEFAULT_SEED = 264101

EXPECTED_SCENARIOS = (
    "bees_and_beehives",
    "armadillo_roll_and_brush",
    "frog_tadpole_froglight",
    "sniffer_dig_and_cooldown",
    "creaking_heart_link_freeze_break",
    "copper_golem_oxidize_and_sort",
    "piglin_barter_gold_and_zombify",
    "equine_genetics_and_camel",
    "parrot_cat_wolf_companions",
    "ear_activation_and_farms",
)

MOB_STATE_RE = re.compile(r"^mob_state\s+id=(\d+)\s+type=(\S+)(?:\s+(.*))?$")
EAR_STATUS_RE = re.compile(r"^ear\s+enabled=(true|false)\s+active=(\d+)\s+inactive=(\d+)")
EAR_MOB_RE = re.compile(r"^ear_mob\s+id=(\d+)\s+active=(true|false)\s+tick_ai=(true|false)")


def _parse_kv(text: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for tok in text.strip().split():
        if "=" in tok:
            k, v = tok.split("=", 1)
            out[k] = v
    return out


def parse_mob_state(line: str) -> Optional[dict[str, str]]:
    clean = wpd.strip_mc_formatting(line).strip()
    m = MOB_STATE_RE.match(clean)
    if not m:
        return None
    kv = _parse_kv(m.group(3) or "")
    kv["id"] = m.group(1)
    kv["type"] = m.group(2)
    return kv


def parse_ear_status(line: str) -> Optional[dict[str, str]]:
    clean = wpd.strip_mc_formatting(line).strip()
    if not EAR_STATUS_RE.match(clean):
        return None
    return _parse_kv(clean)


def parse_ear_mob(line: str) -> Optional[dict[str, str]]:
    clean = wpd.strip_mc_formatting(line).strip()
    if not EAR_MOB_RE.match(clean):
        return None
    return _parse_kv(clean)


def pick_free_ports() -> tuple[int, int]:
    socks = []
    ports = []
    for _ in range(2):
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        s.bind(("127.0.0.1", 0))
        ports.append(s.getsockname()[1])
        socks.append(s)
    for s in socks:
        s.close()
    return ports[0], ports[1]


def start_xbeichen(
    binary: str,
    work_dir: str,
    vanilla_data: str,
    port: int,
    rcon_port: int,
    seed: int = DEFAULT_SEED,
) -> tuple[wpd.ManagedProcess, Any]:
    cmd = [
        os.path.abspath(binary),
        "--bind", "127.0.0.1",
        "--port", str(port),
        "--work-dir", work_dir,
        "--world-dir", os.path.join(work_dir, "world"),
        "--forwarding", "none",
        "--view-distance", "6",
        "--compression", "256",
        "--max-players", "16",
        "--rcon-port", str(rcon_port),
        "--rcon-password", DEFAULT_RCON_PASSWORD,
        "--vanilla-data", os.path.abspath(vanilla_data),
        "--accept-eula",
        "--seed", str(seed),
    ]
    mp = wpd.ManagedProcess(cmd, cwd=work_dir, ready_regex=wpd.READY_XB_RE, label="xbeichen")
    mp.wait_ready(timeout=30.0)
    rcon = wpd.connect_rcon_retry(rcon_port, DEFAULT_RCON_PASSWORD, timeout=15.0)
    return mp, rcon


def rcon_cmd(rcon: Any, cmd: str) -> str:
    return wpd.strip_mc_formatting(rcon.exec(cmd)).strip()


def list_mobs_and_items(rcon: Any) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    raw = rcon_cmd(rcon, "s8_mobs")
    parsed = s8.parse_s8_mobs_output(raw)
    return parsed["mobs"], parsed["items"]


def summon_and_find_id(
    rcon: Any,
    entity_type: str,
    x: float,
    y: float,
    z: float,
) -> int:
    before, _ = list_mobs_and_items(rcon)
    before_ids = {m["id"] for m in before}
    norm = s8.normalize_entity_type(entity_type)
    reply = rcon_cmd(rcon, f"summon {norm} {x:.2f} {y:.2f} {z:.2f}")
    if "Summoned" not in reply:
        raise E2EError(f"summon failed for {norm}: {reply!r}")
    after, _ = list_mobs_and_items(rcon)
    added = [m for m in after if m["id"] not in before_ids]
    if not added:
        raise E2EError(f"summon produced no new mob in s8_mobs for {norm} (reply={reply!r})")
    added.sort(key=lambda m: math.dist((m["x"], m["y"], m["z"]), (x, y, z)))
    return int(added[0]["id"])


def wait_for_loaded(rcon: Any, x: int, y: int, z: int, timeout: float = 15.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if "Test passed" in rcon_cmd(rcon, f"execute if loaded {x} {y} {z}"):
            return
        time.sleep(0.05)
    raise E2EError(f"chunk not loaded at ({x},{y},{z})")


def get_state(rcon: Any, eid: int) -> dict[str, str]:
    raw = rcon_cmd(rcon, f"s8_mob_state {eid}")
    st = parse_mob_state(raw)
    if st is None:
        raise E2EError(f"bad s8_mob_state for {eid}: {raw!r}")
    return st


def item_count(rcon: Any) -> int:
    _, items = list_mobs_and_items(rcon)
    return len(items)


def _record(results: list[dict[str, Any]], name: str, ok: bool, detail: str) -> None:
    results.append({"name": name, "ok": ok, "detail": detail})
    print(f"{'PASS' if ok else 'FAIL'} {name}: {detail}")


def run_all_scenarios(port: int, rcon: Any) -> list[dict[str, Any]]:
    results: list[dict[str, Any]] = []
    client = wpd.WireParityClient("127.0.0.1", port, "ParityBot", protocol=PROTOCOL_779, timeout=15.0)
    try:
        client.connect_and_join(timeout=20.0)
        client.pump_for(0.5)
        rcon_cmd(rcon, "time set 6000")
        rcon_cmd(rcon, "gamerule doMobSpawning false")
        rcon_cmd(rcon, "fill -20 199 -20 20 199 20 minecraft:grass_block")
        rcon_cmd(rcon, "fill -20 200 -20 20 212 20 minecraft:air")
        rcon_cmd(rcon, "tp ParityBot 0.5 200.0 0.5")
        client.pump_for(0.3)
        client.send_move_pos(0.5, 200.0, 0.5, on_ground=True)
        client.pump_for(0.3)
        wait_for_loaded(rcon, 0, 200, 0)

        # 1. bees_and_beehives
        try:
            rcon_cmd(rcon, "setblock 4 202 0 minecraft:beehive[facing=north,honey_level=3]")
            rcon_cmd(rcon, "setblock 4 200 0 minecraft:campfire[lit=true]")
            bee_id = summon_and_find_id(rcon, "minecraft:bee", 4.5, 201.5, 1.5)
            pol = rcon_cmd(rcon, f"s8_mob_action {bee_id} bee_pollinate")
            dep = rcon_cmd(rcon, f"s8_mob_action {bee_id} hive_deposit 4 202 0")
            calm = rcon_cmd(rcon, f"s8_mob_action {bee_id} hive_harvest 4 202 0 {bee_id}")
            rcon_cmd(rcon, "setblock 4 200 0 minecraft:air")
            rcon_cmd(rcon, f"s8_mob_action {bee_id} hive_deposit 4 202 0")
            unsmoked = rcon_cmd(rcon, f"s8_mob_action {bee_id} hive_harvest 4 202 0 999")
            ok = (
                "has_nectar=true" in pol
                and "honey_level=4" in dep
                and "smoked=true angered=false" in calm
                and "smoked=false angered=true" in unsmoked
            )
            _record(results, "bees_and_beehives", ok, f"pol={pol} dep={dep} calm={calm} unsmoked={unsmoked}")
        except Exception as exc:
            _record(results, "bees_and_beehives", False, str(exc))

        # 2. armadillo_roll_and_brush
        try:
            arm_id = summon_and_find_id(rcon, "minecraft:armadillo", -4.5, 200.0, 2.5)
            rcon_cmd(rcon, f"s8_mob_action {arm_id} set_threat 1")
            st_rolled = get_state(rcon, arm_id)
            hp_before = float(st_rolled["hp"])
            hit = rcon_cmd(rcon, f"s8_mob_action {arm_id} hit 7.0")
            st_after = get_state(rcon, arm_id)
            hp_after = float(st_after["hp"])
            dmg_taken = hp_before - hp_after
            items_before = item_count(rcon)
            brush = rcon_cmd(rcon, f"s8_mob_action {arm_id} brush")
            items_after = item_count(rcon)
            # Rolled damage formula: (7.0 - 1.0) * 0.5 = 3.0
            roll_val = st_rolled.get("armadillo_roll", "")
            ok = (
                (roll_val.endswith("Scared") or roll_val.endswith("Rolling"))
                and abs(dmg_taken - 3.0) < 0.05
                and "minecraft:armadillo_scute" in brush
                and items_after > items_before
            )
            _record(
                results,
                "armadillo_roll_and_brush",
                ok,
                f"roll={st_rolled.get('armadillo_roll')} dmg_taken={dmg_taken:.2f} (exp 3.00) brush={brush} items={items_before}->{items_after} hit={hit}",
            )
        except Exception as exc:
            _record(results, "armadillo_roll_and_brush", False, str(exc))

        # 3. frog_tadpole_froglight
        try:
            tad_id = summon_and_find_id(rcon, "minecraft:tadpole", -6.5, 200.0, -2.5)
            grow = rcon_cmd(rcon, f"s8_mob_action {tad_id} tadpole_grow")
            st_frog = get_state(rcon, tad_id)
            mc_reply = rcon_cmd(rcon, "summon minecraft:magma_cube -7.50 200.00 -2.50")
            items_before = item_count(rcon)
            eat = rcon_cmd(rcon, f"s8_mob_action {tad_id} frog_eat minecraft:magma_cube")
            items_after = item_count(rcon)
            ok = (
                "Summoned" in mc_reply
                and st_frog["type"] == "minecraft:frog"
                and "froglight" in eat
                and items_after > items_before
            )
            _record(results, "frog_tadpole_froglight", ok, f"grow={grow} type={st_frog['type']} eat={eat} items={items_before}->{items_after}")
        except Exception as exc:
            _record(results, "frog_tadpole_froglight", False, str(exc))

        # 4. sniffer_dig_and_cooldown
        try:
            sn_id = summon_and_find_id(rcon, "minecraft:sniffer", 6.5, 200.0, -4.5)
            items_before = item_count(rcon)
            dig = rcon_cmd(rcon, f"s8_mob_action {sn_id} sniffer_dig")
            items_after = item_count(rcon)
            st_sn = get_state(rcon, sn_id)
            cd = int(st_sn.get("sniffer_dig_cd", "0"))
            ok = (
                ("torchflower_seeds" in dig or "pitcher_pod" in dig)
                and items_after > items_before
                and cd >= 9000
            )
            _record(results, "sniffer_dig_and_cooldown", ok, f"dig={dig} cd={cd} items={items_before}->{items_after}")
        except Exception as exc:
            _record(results, "sniffer_dig_and_cooldown", False, str(exc))

        # 5. creaking_heart_link_freeze_break
        try:
            rcon_cmd(rcon, "time set 18000")
            rcon_cmd(rcon, "setblock 8 200 0 minecraft:creaking_heart")
            cr_id = summon_and_find_id(rcon, "minecraft:creaking", 5.5, 200.0, 0.5)
            link = rcon_cmd(rcon, f"s8_mob_action {cr_id} creaking_link 8 200 0")
            rcon_cmd(rcon, "tp ParityBot 0.5 200.0 0.5 facing 5.5 201.35 0.5")
            client.pump_for(0.25)
            st_cr0 = get_state(rcon, cr_id)
            hp0 = float(st_cr0["hp"])
            hit = rcon_cmd(rcon, f"s8_mob_action {cr_id} hit 6.0")
            st_cr1 = get_state(rcon, cr_id)
            hp1 = float(st_cr1["hp"])
            rcon_cmd(rcon, "setblock 8 200 0 minecraft:air")
            client.pump_for(0.4)
            chk = rcon_cmd(rcon, f"s8_mob_action {cr_id} creaking_check_heart")
            st_cr2 = parse_mob_state(rcon_cmd(rcon, f"s8_mob_state {cr_id}"))
            tearing_or_gone = (st_cr2 is None) or (st_cr2.get("creaking_teardown") == "true") or ("alive=false" in chk)
            rcon_cmd(rcon, "time set 6000")
            ok = (
                st_cr0.get("creaking_linked") == "true"
                and st_cr0.get("creaking_can_move") == "false"
                and abs(hp0 - hp1) < 0.01
                and "applied=false" in hit
                and tearing_or_gone
            )
            _record(results, "creaking_heart_link_freeze_break", ok, f"link={link} freeze={st_cr0.get('creaking_can_move')} hp={hp0}->{hp1} hit={hit} chk={chk} state_after={st_cr2}")
        except Exception as exc:
            rcon_cmd(rcon, "time set 6000")
            _record(results, "creaking_heart_link_freeze_break", False, str(exc))

        # 6. copper_golem_oxidize_and_sort
        try:
            cg_id = summon_and_find_id(rcon, "minecraft:copper_golem", -2.5, 200.0, 6.5)
            wax = rcon_cmd(rcon, f"s8_mob_action {cg_id} wax")
            scrape = rcon_cmd(rcon, f"s8_mob_action {cg_id} scrape")
            ox = rcon_cmd(rcon, f"s8_mob_action {cg_id} oxidize")
            rcon_cmd(rcon, "setblock -2 200 8 minecraft:copper_chest")
            rcon_cmd(rcon, "setblock -4 200 8 minecraft:chest")
            rcon_cmd(rcon, "item replace block -2 200 8 container.0 with minecraft:diamond 4")
            sort_res = rcon_cmd(rcon, f"s8_mob_action {cg_id} copper_sort -2 200 8 -4 200 8")
            dst_chk = rcon_cmd(rcon, "execute if items block -4 200 8 container.* minecraft:diamond")
            ok = (
                "waxed=true" in wax
                and "scraped=true" in scrape
                and "Exposed" in ox
                and "moved=true" in sort_res
                and "Count: 4" in dst_chk
            )
            _record(results, "copper_golem_oxidize_and_sort", ok, f"wax={wax} scrape={scrape} ox={ox} sort={sort_res} dst={dst_chk}")
        except Exception as exc:
            _record(results, "copper_golem_oxidize_and_sort", False, str(exc))

        # 7. piglin_barter_gold_and_zombify
        try:
            pg_id = summon_and_find_id(rcon, "minecraft:piglin", 10.5, 200.0, 4.5)
            items_before = item_count(rcon)
            barter = rcon_cmd(rcon, f"s8_mob_action {pg_id} piglin_barter")
            items_after = item_count(rcon)
            zomb = rcon_cmd(rcon, f"s8_mob_action {pg_id} piglin_zombify")
            st_pg = get_state(rcon, pg_id)
            ok = (
                "item=minecraft:" in barter
                and items_after > items_before
                and "zombified_piglin" in zomb
                and st_pg["type"] == "minecraft:zombified_piglin"
            )
            _record(results, "piglin_barter_gold_and_zombify", ok, f"barter={barter} zomb={zomb} type={st_pg['type']} items={items_before}->{items_after}")
        except Exception as exc:
            _record(results, "piglin_barter_gold_and_zombify", False, str(exc))

        # 8. equine_genetics_and_camel
        try:
            h1 = summon_and_find_id(rcon, "minecraft:horse", -10.5, 200.0, -6.5)
            h2 = summon_and_find_id(rcon, "minecraft:horse", -12.5, 200.0, -6.5)
            dk = summon_and_find_id(rcon, "minecraft:donkey", -10.5, 200.0, -8.5)
            br_h = rcon_cmd(rcon, f"s8_mob_action {h1} breed {h2}")
            br_m = rcon_cmd(rcon, f"s8_mob_action {h1} breed {dk}")
            m_h = re.search(r"child_id=(\d+)", br_h)
            foal_ok = False
            if m_h:
                st_foal = get_state(rcon, int(m_h.group(1)))
                fhp = float(st_foal.get("eq_max_hp", "0"))
                fspd = float(st_foal.get("eq_speed", "0"))
                foal_ok = (15.0 <= fhp <= 30.0) and (0.11 <= fspd <= 0.34)
            cam = summon_and_find_id(rcon, "minecraft:camel", -14.5, 200.0, -6.5)
            sit1 = rcon_cmd(rcon, f"s8_mob_action {cam} camel_sit")
            dash_denied = rcon_cmd(rcon, f"s8_mob_action {cam} camel_dash")
            sit2 = rcon_cmd(rcon, f"s8_mob_action {cam} camel_sit")
            dash_ok = rcon_cmd(rcon, f"s8_mob_action {cam} camel_dash")
            ok = (
                foal_ok
                and "child_type=minecraft:mule" in br_m
                and "sitting=true" in sit1
                and "denied camel_dash" in dash_denied
                and "sitting=false" in sit2
                and "ok camel_dash" in dash_ok
                and "cooldown=55" in dash_ok
            )
            _record(results, "equine_genetics_and_camel", ok, f"foal={br_h} mule={br_m} dash_denied={dash_denied} dash_ok={dash_ok}")
        except Exception as exc:
            _record(results, "equine_genetics_and_camel", False, str(exc))

        # 9. parrot_cat_wolf_companions
        try:
            par = summon_and_find_id(rcon, "minecraft:parrot", 2.5, 200.0, -6.5)
            perch = rcon_cmd(rcon, f"s8_mob_action {par} parrot_perch 1")
            mimic = rcon_cmd(rcon, f"s8_mob_action {par} parrot_mimic minecraft:creeper")
            cat = summon_and_find_id(rcon, "minecraft:cat", 4.5, 200.0, -6.5)
            cr_near = summon_and_find_id(rcon, "minecraft:creeper", 5.5, 200.0, -6.5)
            deter = rcon_cmd(rcon, f"s8_mob_action {cat} cat_deter_test {cr_near}")
            gift_res = ""
            for _ in range(12):
                gift_res = rcon_cmd(rcon, f"s8_mob_action {cat} cat_wake_gift")
                if "item=minecraft:" in gift_res:
                    break
            wolf = summon_and_find_id(rcon, "minecraft:wolf", 6.5, 200.0, -6.5)
            eq = rcon_cmd(rcon, f"s8_mob_action {wolf} wolf_equip_armor")
            whp0 = float(get_state(rcon, wolf)["hp"])
            rcon_cmd(rcon, f"s8_mob_action {wolf} hit 10.0")
            st_w1 = get_state(rcon, wolf)
            whp1 = float(st_w1["hp"])
            dur1 = int(st_w1.get("wolf_armor_dur", "0"))
            rep = rcon_cmd(rcon, f"s8_mob_action {wolf} wolf_repair")
            dur2 = int(get_state(rcon, wolf).get("wolf_armor_dur", "0"))
            ok = (
                "shoulder=1" in perch
                and "imitate.creeper" in mimic
                and "fuse=0" in deter
                and "item=minecraft:" in gift_res
                and "equipped=true" in eq
                and abs(whp0 - whp1) < 0.01
                and dur1 == 54
                and "repaired=true" in rep
                and dur2 == 62
            )
            _record(results, "parrot_cat_wolf_companions", ok, f"perch={perch} mimic={mimic} deter={deter} gift={gift_res} wolf_hp={whp0}->{whp1} dur={dur1}->{dur2}")
        except Exception as exc:
            _record(results, "parrot_cat_wolf_companions", False, str(exc))

        # 10. ear_activation_and_farms
        try:
            rcon_cmd(rcon, "fill 40 199 0 46 199 5 minecraft:stone")
            rcon_cmd(rcon, "fill 40 200 0 46 205 5 minecraft:air")
            near_id = summon_and_find_id(rcon, "minecraft:cow", 2.5, 200.0, 2.5)
            far_id = summon_and_find_id(rcon, "minecraft:cow", 42.5, 200.0, 2.5)
            farm_id = summon_and_find_id(rcon, "minecraft:villager", 44.5, 200.0, 2.5)
            rcon_cmd(rcon, f"s8_mob_action {farm_id} ear_farm_mark 1")
            rcon_cmd(rcon, f"s8_mob_action {near_id} set_age 500")
            rcon_cmd(rcon, f"s8_mob_action {far_id} set_age 500")
            rcon_cmd(rcon, f"s8_mob_action {farm_id} set_age 500")
            rcon_cmd(rcon, "s8_ear config 16 16 24 8 8 16 24")
            client.pump_for(0.5)
            st_status = parse_ear_status(rcon_cmd(rcon, "s8_ear status"))
            near_ear = parse_ear_mob(rcon_cmd(rcon, f"s8_ear check {near_id}"))
            far_ear = parse_ear_mob(rcon_cmd(rcon, f"s8_ear check {far_id}"))
            farm_ear = parse_ear_mob(rcon_cmd(rcon, f"s8_ear check {farm_id}"))
            ok = (
                st_status is not None
                and st_status.get("enabled") == "true"
                and int(st_status.get("inactive", "0")) >= 1
                and near_ear is not None
                and near_ear.get("active") == "true"
                and near_ear.get("tick_ai") == "true"
                and far_ear is not None
                and far_ear.get("active") == "false"
                and farm_ear is not None
                and farm_ear.get("active") == "true"
                and farm_ear.get("farm_marked") == "true"
            )
            _record(results, "ear_activation_and_farms", ok, f"status={st_status} near={near_ear} far={far_ear} farm={farm_ear}")
        except Exception as exc:
            _record(results, "ear_activation_and_farms", False, str(exc))
    finally:
        client.close()
    return results


def parse_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="XBeichen Mob AI & EAR Parity E2E (protocol 779)")
    ap.add_argument("--xbeichen", metavar="BIN", default=None)
    ap.add_argument("--vanilla-data", default=wpd.DEFAULT_VANILLA_DATA)
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED)
    ap.add_argument("--json-out", default=None)
    ap.add_argument("--self-test", action="store_true")
    return ap.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    args = parse_args(argv)
    if args.self_test:
        assert len(EXPECTED_SCENARIOS) == 10
        st = parse_mob_state("mob_state id=7 type=minecraft:wolf hp=8.0 max_hp=8.0 wolf_armor_dur=54")
        assert st and st["id"] == "7" and st["wolf_armor_dur"] == "54"
        es = parse_ear_status("ear enabled=true active=3 inactive=2 animals=32")
        assert es and es["active"] == "3" and es["inactive"] == "2"
        em = parse_ear_mob("ear_mob id=9 active=true tick_ai=true farm_marked=true")
        assert em and em["farm_marked"] == "true"
        print("PASS mobs_ai_parity_e2e --self-test: 10 scenarios, parsers, CLI")
        return 0

    if not args.xbeichen or not os.path.isfile(args.xbeichen):
        print(f"error: --xbeichen binary not found: {args.xbeichen}", file=sys.stderr)
        return 2
    if not os.path.isdir(args.vanilla_data):
        print(f"error: --vanilla-data directory not found: {args.vanilla_data}", file=sys.stderr)
        return 2

    work_dir = tempfile.mkdtemp(prefix="xb_mobs_parity_")
    port, rcon_port = pick_free_ports()
    mp: Optional[wpd.ManagedProcess] = None
    report: dict[str, Any] = {"engine": "xbeichen", "protocol": PROTOCOL_779, "scenarios": []}
    try:
        mp, rcon = start_xbeichen(args.xbeichen, work_dir, args.vanilla_data, port, rcon_port, args.seed)
        results = run_all_scenarios(port, rcon)
        report["scenarios"] = results
        report["passed"] = sum(1 for r in results if r["ok"])
        report["total"] = len(results)
        report["ok"] = report["passed"] == len(EXPECTED_SCENARIOS)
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

    print(f"mobs_ai_parity_e2e: {report.get('passed', 0)}/{report.get('total', 0)} passed")
    return 0 if report.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
