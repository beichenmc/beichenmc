#!/usr/bin/env python3
"""Live TCP+RCON E2E test for Spectator Click-to-POV (MC 26.4 / protocol 778).

Verifies:
  1. Disallows self-spectating via ATTACK and INTERACT
  2. Disallows spectating another Spectator player
  3. Left-click (PLAY_SB_ATTACK) on a Survival player enters POV with no damage
  4. Target movement syncs the spectator's server position & loaded chunk center
  5. Sneak (PLAY_SB_PLAYER_INPUT with INPUT_SHIFT) exits POV back to self
  6. Entity interact (PLAY_SB_INTERACT) on a mob enters mob POV
  7. Killing/removing the spectated mob auto-exits POV back to self
  8. Target switching to Spectator auto-exits POV back to self
  9. Target disconnecting auto-exits POV back to self
 10. Target dying auto-exits POV back to self
"""

from __future__ import annotations

import argparse
import os
import re
import socket
import sys
import tempfile
import time
from typing import Optional

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import stage2_e2e as s2  # noqa: E402
import stage5_e2e as s5  # noqa: E402
import stage8_e2e as s8  # noqa: E402

PLAY_CB_SET_CAMERA = 96
DEFAULT_PORT = 32110
DEFAULT_RCON_PORT = 32111
DEFAULT_VANILLA_DATA = os.environ.get("XBEICHEN_VANILLA_DATA") or (
    os.path.join(os.path.dirname(SCRIPT_DIR), "vanilla-data")
    if os.path.isdir(os.path.join(os.path.dirname(SCRIPT_DIR), "vanilla-data"))
    else os.path.abspath(os.path.join(SCRIPT_DIR, "..", "..", "beichen", "beichenmc", "vanilla-data"))
)
DEFAULT_RCON_PASSWORD = "spectator_e2e_pw"


class SpectatorClient(s8.Stage8MCClient):
    """Stage8 client that records ClientboundSetCamera and chunk-center updates."""

    def __init__(self, host: str, port: int, name: str, timeout: float = 10.0) -> None:
        super().__init__(host, port, name, timeout=timeout)
        self.camera_events: list[int] = []
        self.chunk_centers: list[tuple[int, int]] = []

    def handle_play_packet(self, pkt_id: int, payload: bytes) -> None:
        if pkt_id == PLAY_CB_SET_CAMERA:
            r = s2.PacketReader(payload)
            eid = r.read_varint()
            self.camera_events.append(eid)
            return
        if pkt_id == s2.PLAY_CB_SET_CHUNK_CACHE_CENTER:
            r = s2.PacketReader(payload)
            cx = r.read_varint()
            cz = r.read_varint()
            self.chunk_centers.append((cx, cz))
        super().handle_play_packet(pkt_id, payload)

    def send_interact(
        self,
        entity_id: int,
        hand: int = 0,
        x: float = 0.0,
        y: float = 0.0,
        z: float = 0.0,
        secondary: bool = False,
    ) -> None:
        payload = s5.encode_interact(entity_id, hand, x, y, z, secondary)
        self.send(s5.PLAY_SB_INTERACT, payload)

    def send_player_input(self, flags: int) -> None:
        w = s2.PacketWriter()
        w.write_u8(flags & 0xFF)
        self.send(s5.PLAY_SB_PLAYER_INPUT, w.to_bytes())

    def drain_once(self, timeout: float = 0.05) -> None:
        try:
            pkt_id, payload = self.recv_packet(timeout=timeout)
            self.handle_play_packet(pkt_id, payload)
        except (socket.timeout, TimeoutError, s2.E2EError, OSError):
            pass

    def pos(self) -> tuple[float, float, float]:
        p = self.play.player_position
        if not p:
            raise AssertionError(f"{self.name} has no player_position yet")
        return float(p["x"]), float(p["y"]), float(p["z"])

    def clear_camera(self) -> None:
        self.camera_events.clear()

    def clear_centers(self) -> None:
        self.chunk_centers.clear()


def connect_spec_client(
    port: int,
    name: str,
    timeout: float = 15.0,
) -> SpectatorClient:
    c = SpectatorClient("127.0.0.1", port, name, timeout=timeout)
    c.complete_login(forwarding_secret=None, timeout=timeout)
    c.complete_configuration(echo_known_packs=True, timeout=timeout)
    s5.wait_join_survival(c, expected_chunks=25)
    c.pump_until(
        lambda: c.play.player_position is not None and c.play.player_id > 0,
        f"{name} initial position & entity id",
        timeout=timeout,
    )
    return c


def parse_hp(reply: str) -> float:
    m = re.search(r"\bhp=([0-9.eE+-]+)", reply)
    if not m:
        raise AssertionError(f"Could not parse hp from xhealth reply: {reply!r}")
    return float(m.group(1))


def pump_all(clients: list[SpectatorClient], duration_s: float) -> None:
    deadline = time.monotonic() + duration_s
    while time.monotonic() < deadline:
        for c in clients:
            c.drain_once(timeout=0.03)


def wait_for_camera(
    client: SpectatorClient,
    expected_eid: int,
    all_clients: list[SpectatorClient],
    desc: str,
    timeout: float = 5.0,
) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if expected_eid in client.camera_events:
            return
        for c in all_clients:
            c.drain_once(timeout=0.03)
    raise AssertionError(
        f"Timed out waiting for SET_CAMERA({expected_eid}) [{desc}]; got={client.camera_events}"
    )


def wait_no_camera(
    client: SpectatorClient,
    all_clients: list[SpectatorClient],
    desc: str,
    duration_s: float = 0.4,
) -> None:
    pump_all(all_clients, duration_s)
    if client.camera_events:
        raise AssertionError(
            f"Expected NO SET_CAMERA [{desc}], but got={client.camera_events}"
        )


def assert_step(name: str) -> None:
    print(f"PASS: {name}", flush=True)


def run_suite(
    binary: str,
    port: int,
    rcon_port: int,
    vanilla_data: Optional[str],
) -> int:
    work_dir = tempfile.mkdtemp(prefix="xbeichen-spectator-e2e-")
    proc, bound_port, bound_rcon, _has_vd = s2.start_xbeichen(
        binary=binary,
        work_dir=work_dir,
        port=port,
        rcon_port=rcon_port,
        rcon_password=DEFAULT_RCON_PASSWORD,
        vanilla_data=vanilla_data,
        view_distance=2,
        compression=256,
        max_players=10,
        accept_eula=True,
    )
    clients: list[SpectatorClient] = []
    rcon: Optional[s2.RconClient] = None
    try:
        rcon = s2.RconClient("127.0.0.1", bound_rcon, timeout=10.0)
        req_id, resp_id = rcon.auth(DEFAULT_RCON_PASSWORD, timeout=10.0)
        assert resp_id == req_id, f'RCON auth failed: {req_id} != {resp_id}'

        p1 = connect_spec_client(bound_port, "SpecOne")
        clients.append(p1)
        p2 = connect_spec_client(bound_port, "SurvTwo")
        clients.append(p2)

        assert "spectator" in rcon.exec("xgamemode SpecOne spectator").lower()
        assert "survival" in rcon.exec("xgamemode SurvTwo survival").lower()
        pump_all(clients, 0.25)

        p1_x, p1_y, p1_z = p1.pos()
        rcon.exec(f"tp SurvTwo {p1_x + 1.5:.2f} {p1_y:.2f} {p1_z:.2f}")
        pump_all(clients, 0.25)

        # 1. Self-spectate disallowed (ATTACK and INTERACT)
        p1.clear_camera()
        p1.send_attack(p1.play.player_id)
        p1.send_interact(p1.play.player_id)
        wait_no_camera(p1, clients, "self-spectate")
        assert_step("self_spectate_disallowed")

        # 2. Spectating another Spectator disallowed
        p3 = connect_spec_client(bound_port, "SpecThree")
        clients.append(p3)
        assert "spectator" in rcon.exec("xgamemode SpecThree spectator").lower()
        rcon.exec(f"tp SpecThree {p1_x + 1.0:.2f} {p1_y:.2f} {p1_z:.2f}")
        pump_all(clients, 0.25)
        p1.clear_camera()
        p1.send_attack(p3.play.player_id)
        p1.send_interact(p3.play.player_id)
        wait_no_camera(p1, clients, "spectate-other-spectator")
        p3.close()
        clients.remove(p3)
        pump_all(clients, 0.2)
        assert_step("spectate_other_spectator_disallowed")

        # 3. Left-click (ATTACK) on Survival player enters POV & deals no damage
        hp_before = parse_hp(rcon.exec("xhealth SurvTwo"))
        p1.clear_camera()
        p1.send_attack(p2.play.player_id)
        wait_for_camera(p1, p2.play.player_id, clients, "attack-player-enter-pov")
        hp_after = parse_hp(rcon.exec("xhealth SurvTwo"))
        if abs(hp_after - hp_before) > 1e-4:
            raise AssertionError(f"Spectator attack dealt damage: {hp_before} -> {hp_after}")
        assert_step("attack_player_enters_pov_no_damage")

        # 4. Target moves across chunk boundary -> spectator server pos & chunks follow
        p1.clear_centers()
        cur_x, cur_y, cur_z = p2.pos()
        target_x = cur_x + 36.0  # crosses at least 2 chunk boundaries
        target_cx = int(target_x) >> 4
        steps = 12
        for step in range(1, steps + 1):
            nx = cur_x + (target_x - cur_x) * (step / steps)
            p2.send_move_pos_rot(nx, cur_y, cur_z, 90.0, 10.0, True)
            pump_all(clients, 0.08)
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if any(cx >= target_cx - 1 for cx, _ in p1.chunk_centers):
                break
            pump_all(clients, 0.05)
        if not any(cx >= target_cx - 1 for cx, _ in p1.chunk_centers):
            raise AssertionError(
                f"Spectator chunk center did not follow target to chunk>={target_cx - 1}; centers={p1.chunk_centers}"
            )
        assert_step("target_move_syncs_spectator_chunk_center")

        # 5. Sneak (PLAYER_INPUT with INPUT_SHIFT) exits POV back to self
        p1.clear_camera()
        p1.send_player_input(s5.INPUT_SHIFT)
        wait_for_camera(p1, p1.play.player_id, clients, "sneak-exit-pov")
        p1.send_player_input(0)
        pump_all(clients, 0.15)
        assert_step("sneak_exits_pov")

        # 6. Entity interact on a mob enters mob POV
        new_mob = s8.summon_and_locate(
            rcon,
            f"summon minecraft:cow {p1_x:.2f} {p1_y:.2f} {p1_z:.2f}",
            "minecraft:cow",
            p1_x,
            p1_y,
            p1_z,
        )
        mob_eid = int(new_mob["id"])
        rcon.exec(f"tp SpecOne {new_mob['x']:.2f} {new_mob['y']:.2f} {new_mob['z']:.2f}")
        pump_all(clients, 0.25)
        p1.clear_camera()
        p1.send_interact(mob_eid, hand=0, x=0.0, y=0.0, z=0.0, secondary=False)
        wait_for_camera(p1, mob_eid, clients, "interact-mob-enter-pov")
        assert_step("interact_mob_enters_pov")

        # 7. Killing/removing the mob auto-exits POV back to self
        p1.clear_camera()
        rcon.exec(f"s8_kill_mob {mob_eid}")
        wait_for_camera(p1, p1.play.player_id, clients, "mob-killed-auto-exit")
        assert_step("mob_kill_auto_exits_pov")

        # 8. Target switches to Spectator -> auto-exits POV back to self
        rcon.exec(f"tp SurvTwo {new_mob['x'] + 1.0:.2f} {new_mob['y']:.2f} {new_mob['z']:.2f}")
        pump_all(clients, 0.25)
        p1.clear_camera()
        p1.send_attack(p2.play.player_id)
        wait_for_camera(p1, p2.play.player_id, clients, "re-enter-p2-for-gamemode")
        p1.clear_camera()
        assert "spectator" in rcon.exec("xgamemode SurvTwo spectator").lower()
        wait_for_camera(p1, p1.play.player_id, clients, "target-to-spectator-auto-exit")
        assert_step("target_switch_to_spectator_auto_exits_pov")

        # 9. Target disconnects -> auto-exits POV back to self
        assert "survival" in rcon.exec("xgamemode SurvTwo survival").lower()
        pump_all(clients, 0.2)
        p1.clear_camera()
        p1.send_interact(p2.play.player_id, hand=0, x=0.0, y=0.0, z=0.0, secondary=False)
        wait_for_camera(p1, p2.play.player_id, clients, "re-enter-p2-for-disconnect")
        p1.clear_camera()
        p2.close()
        clients.remove(p2)
        wait_for_camera(p1, p1.play.player_id, clients, "target-disconnect-auto-exit")
        assert_step("target_disconnect_auto_exits_pov")

        # 10. Target dies -> auto-exits POV back to self
        p4 = connect_spec_client(bound_port, "SurvFour")
        clients.append(p4)
        assert "survival" in rcon.exec("xgamemode SurvFour survival").lower()
        rcon.exec(f"tp SurvFour {new_mob['x'] + 1.0:.2f} {new_mob['y']:.2f} {new_mob['z']:.2f}")
        pump_all(clients, 0.25)
        p1.clear_camera()
        p1.send_attack(p4.play.player_id)
        wait_for_camera(p1, p4.play.player_id, clients, "enter-p4-for-death")
        p1.clear_camera()
        rcon.exec("xdamage SurvFour 100")
        wait_for_camera(p1, p1.play.player_id, clients, "target-death-auto-exit")
        assert_step("target_death_auto_exits_pov")

        print("SPECTATOR_POV_E2E: 10/10 PASS", flush=True)
        return 0
    finally:
        for c in clients:
            try:
                c.close()
            except Exception:
                pass
        if rcon is not None:
            try:
                rcon.close()
            except Exception:
                pass
        proc.stop()


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, help="Path to xbeichen binary")
    parser.add_argument("--port", type=int, default=DEFAULT_PORT, help="TCP game port (32100-32199)")
    parser.add_argument("--rcon-port", type=int, default=DEFAULT_RCON_PORT, help="RCON port (32100-32199)")
    parser.add_argument("--vanilla-data", default=DEFAULT_VANILLA_DATA, help="Path to vanilla-data dir")
    args = parser.parse_args(argv)
    vanilla_data = args.vanilla_data if args.vanilla_data and os.path.isdir(args.vanilla_data) else None
    return run_suite(args.bin, args.port, args.rcon_port, vanilla_data)


if __name__ == "__main__":
    raise SystemExit(main())
