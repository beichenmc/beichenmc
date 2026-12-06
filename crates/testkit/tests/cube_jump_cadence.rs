//! Cube-mob jump cadence and size boost (`AbstractCubeMob.CubeMobMoveControl.tick`, `AbstractCubeMob`).
//! A jump assigns the countdown `getJumpDelay()` (`AbstractCubeMob`: `nextInt(20) + 10` for a slime,
//! four times that for a magma cube, `MagmaCube`). A magma cube's jump also adds `size * 0.1` to the upward
//! speed (`MagmaCube`, `jumpFromGround` sets the speed outright).

use beichen_player::entity::store::EntData;
use beichen_player::GAMEMODE_SURVIVAL;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "CubeJumpCadence";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -10.5, 201.0, -10.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 18000");
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    srv.settle_entities();
    (srv, c)
}

/// The delays a cube assigns: each jump sets `slime_jump_delay` to a fresh `getJumpDelay()`, and the countdown only
/// falls, so every rise of the field is one jump's assignment. Reading the field counts the rule itself, not ticks.
fn assigned_delays(srv: &mut TestServer, eid: i32, ticks: u32) -> Vec<i32> {
    let mut out = Vec::new();
    let mut prev = 0;
    for _ in 0..ticks {
        srv.tick_n(1);
        let delay = match srv.server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::Mob(m)) => m.ai.state.slime_jump_delay,
            _ => panic!("the cube stays alive"),
        };
        if delay > prev {
            out.push(delay);
        }
        prev = delay;
    }
    out
}

/// `MagmaCube.getJumpDelay` is `super.getJumpDelay() * 4` (`MagmaCube`): a tiny magma cube with no target
/// assigns `(nextInt(20) + 10) * 4`, so 40 to 116, on every jump. The slime cadence (10 to 29) must not reach it.
#[test]
fn a_tiny_magma_cube_assigns_four_times_the_slime_delay() {
    let (mut srv, _c) = boot();
    let eid = srv.summon_eid("minecraft:magma_cube", 10.5, 201.0, 10.5, "{Size:0}");
    let delays = assigned_delays(&mut srv, eid, 500);
    assert!(delays.len() >= 3, "a tiny magma cube jumps repeatedly in 500 ticks, got {delays:?}");
    assert!(
        delays.iter().all(|d| (40..=116).contains(d)),
        "a tiny magma cube assigns (10..=29) * 4 on every jump, got {delays:?}"
    );
}

/// A tiny slime keeps the plain `nextInt(20) + 10` delay (`AbstractCubeMob`): 10 to 29. The magma `* 4`
/// must not leak onto slimes.
#[test]
fn a_tiny_slime_assigns_the_plain_delay() {
    let (mut srv, _c) = boot();
    let eid = srv.summon_eid("minecraft:slime", 10.5, 201.0, 10.5, "{Size:0}");
    let delays = assigned_delays(&mut srv, eid, 300);
    assert!(delays.len() >= 3, "a tiny slime jumps repeatedly in 300 ticks, got {delays:?}");
    assert!(
        delays.iter().all(|d| (10..=29).contains(d)),
        "a tiny slime assigns nextInt(20) + 10 on every jump, got {delays:?}"
    );
}

/// `MagmaCube.jumpFromGround` (`MagmaCube`) sets the upward speed to `getJumpPower() + getSize() * 0.1`.
/// A size-3 magma cube and a size-3 slime leave the ground on the same tick (both start with no jump delay), so their
/// speeds differ by 0.3 at the jump and by 0.3 times the 0.98 vertical air drag one tick later.
#[test]
fn a_magma_cube_leaves_the_ground_faster_by_a_tenth_of_its_size() {
    let (mut srv, _c) = boot();
    let magma = srv.summon_eid("minecraft:magma_cube", 10.5, 201.0, 0.5, "{Size:2}");
    let slime = srv.summon_eid("minecraft:slime", 10.5, 201.0, 8.5, "{Size:2}");
    let (mut magma_vy, mut slime_vy) = (None, None);
    for _ in 0..200 {
        srv.tick_n(1);
        if magma_vy.is_none() {
            let vy = srv.server.entity_of(magma).expect("magma cube").vel.y;
            if vy > 0.0 {
                magma_vy = Some(vy);
            }
        }
        if slime_vy.is_none() {
            let vy = srv.server.entity_of(slime).expect("slime").vel.y;
            if vy > 0.0 {
                slime_vy = Some(vy);
            }
        }
        if magma_vy.is_some() && slime_vy.is_some() {
            break;
        }
    }
    let (m, s) = (magma_vy.expect("the magma cube jumps"), slime_vy.expect("the slime jumps"));
    assert!(
        (m - s - 0.3 * 0.98).abs() < 1e-3,
        "size-3 magma leaves faster by 0.3 at takeoff (0.294 after one air tick): magma {m}, slime {s}"
    );
}
