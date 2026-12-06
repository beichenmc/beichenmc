//! Mobs stay inside walls and under roofs. A mob's box is swept against block
//! shapes by `Entity.move` → `collide` (`Entity`, sweep at 1250): horizontal
//! movement is clipped by a wall, a jump is clipped by a ceiling, and a step-up
//! is at most `maxUpStep` (`Attributes.STEP_HEIGHT`, 0.6 by default,
//! `Attributes`). A bed wake-up places the body on the bed-side
//! dismount spot (`LivingEntity`). None of that may let a mob
//! leave a sealed room or stand above its roof.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Cage";
/// Platform stone top (`setup_platform`): feet of a mob standing on it.
const FLOOR_Y: f64 = 201.0;
/// Jump apex above the feet of a grounded mob (`jump_strength` 0.42, gravity
/// 0.08 with drag): ~1.25 blocks. Rounded up for slack.
const JUMP_APEX: f64 = 1.3;
/// Interior of the room is `x` in `0..=8`, `z` in `-1..=7`; the pen's centre
/// bounds for a mob that is inside it, and the test's containment limits.
const PEN_X: (f64, f64) = (0.0, 9.0);
const PEN_Z: (f64, f64) = (-1.0, 8.0);

/// Interior of the room is `x` in `0..=8`, `z` in `-1..=7`. Walls sit at
/// `x = -1, 9` and `z = -2, 8`; `top_y` is the highest wall block, and a
/// stone roof at `y = 204` is added when `roof` is set.
fn room(srv: &mut TestServer, top_y: i32, roof: bool) {
    srv.cmd(&format!("fill -1 201 -2 9 {top_y} -2 minecraft:stone"));
    srv.cmd(&format!("fill -1 201 8 9 {top_y} 8 minecraft:stone"));
    srv.cmd(&format!("fill -1 201 -2 -1 {top_y} 8 minecraft:stone"));
    srv.cmd(&format!("fill 9 201 -2 9 {top_y} 8 minecraft:stone"));
    if roof {
        srv.cmd("fill -1 204 -2 9 204 8 minecraft:stone");
    }
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) {
    // `{}` skips `finalizeSpawn`: a plain zombie can be a baby chicken jockey,
    // whose box the containment test would measure instead of the adult's.
    srv.summon_plain(kind, x, y, z);
}

/// A red bed, head at `(x, 201, 0)` and foot at `(x, 201, -1)`.
fn bed(srv: &mut TestServer, x: i32) {
    srv.cmd(&format!("setblock {x} 201 0 minecraft:red_bed[part=head,facing=south]"));
    srv.cmd(&format!("setblock {x} 201 -1 minecraft:red_bed[part=foot,facing=south]"));
}

fn villager_summon(srv: &mut TestServer, x: i32, z: i32) {
    let out = srv.cmd(&format!(
        "summon minecraft:villager {x} 201 {z} {{VillagerData:{{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}}}"
    ));
    assert!(out.contains("Summoned"), "villager summon failed: {out}");
}

/// One mob this test can contain: its eid, type, `(feet, top)`, centre x/z, and
/// whether a villager is asleep in its bed.
struct Contained {
    eid: i32,
    ty: String,
    feet: f64,
    top: f64,
    x: f64,
    z: f64,
    sleeping: bool,
}

/// Every villager, zombie and cow in the world. Natural spawning adds ambient
/// bats (which fly over the walls) and animals far outside the room, so the
/// caller picks out the pen's mobs by eid, not by type.
fn contained(srv: &TestServer) -> Vec<Contained> {
    const KINDS: [&str; 3] = ["minecraft:villager", "minecraft:zombie", "minecraft:cow"];
    srv.server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| {
            let EntData::Mob(mob) = &e.data else { return None };
            if !KINDS.contains(&mob.type_name()) {
                return None;
            }
            let sleeping = matches!(mob.variant, MobVariant::Villager { sleeping: true, .. });
            let (_, h) = mob.dims();
            let feet = e.feet_pos();
            Some(Contained {
                eid: e.eid,
                ty: mob.type_name().to_string(),
                feet: feet.y,
                top: feet.y + h as f64,
                x: e.pos.x,
                z: e.pos.z,
                sleeping,
            })
        })
        .collect()
}

/// Run `ticks` and check, after every tick, that each pen mob's feet stay at or
/// above the floor and at or below `feet_max`, its top stays at or below
/// `top_max`, and its box stays within the `x`/`z` bounds. The pen mobs are the
/// ones inside the room footprint when the run starts; a sleeping villager is
/// skipped while it sleeps (its bed box is not the standing box) and checked
/// once awake. Returns the first violation, if any.
fn run_checked(srv: &mut TestServer, ticks: u32, feet_max: f64, top_max: f64) -> Option<String> {
    let inside = |c: &Contained| c.x >= PEN_X.0 && c.x <= PEN_X.1 && c.z >= PEN_Z.0 && c.z <= PEN_Z.1;
    let pen: Vec<i32> = contained(srv).iter().filter(|c| inside(c)).map(|c| c.eid).collect();
    for t in 0..ticks {
        srv.tick();
        for c in contained(srv).iter().filter(|c| pen.contains(&c.eid) && !c.sleeping) {
            if c.feet < FLOOR_Y - 0.01 {
                return Some(format!("tick {t}: {} fell through the floor (feet {:.3})", c.ty, c.feet));
            }
            if c.feet > feet_max + 1e-6 {
                return Some(format!("tick {t}: {} climbed too high (feet {:.3} > {feet_max})", c.ty, c.feet));
            }
            if c.top > top_max + 1e-6 {
                return Some(format!("tick {t}: {} rose through the roof (top {:.3} > {top_max})", c.ty, c.top));
            }
            if !inside(c) {
                return Some(format!("tick {t}: {} left the pen at ({:.2}, {:.2})", c.ty, c.x, c.z));
            }
        }
    }
    None
}

#[test]
fn sealed_room_keeps_mobs_under_the_roof() {
    // Walls 3 high (`top_y` 203) and a roof at 204. A live hunting zombie makes
    // the villagers panic and flee into the walls.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -8.5, 201.0, -8.5);
    c.sync(&mut srv, 4);
    room(&mut srv, 203, true);
    srv.cmd("time set 6000");
    villager_summon(&mut srv, 2, 3);
    villager_summon(&mut srv, 4, 3);
    villager_summon(&mut srv, 6, 3);
    summon(&mut srv, "zombie", 4.0, 201.0, 6.0);
    summon(&mut srv, "cow", 1.0, 201.0, 0.0);
    let violation = run_checked(&mut srv, 600, f64::INFINITY, 204.0);
    assert!(violation.is_none(), "{}", violation.unwrap_or_default());
}

#[test]
fn two_high_wall_is_not_climbed() {
    // Walls 2 high (`top_y` 202), no roof. A mob cannot step (0.6) or jump
    // (~1.25) onto a 2-block wall, so no mob may ever get its feet above the
    // jump apex, which is below the wall top at 203.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -8.5, 201.0, -8.5);
    c.sync(&mut srv, 4);
    room(&mut srv, 202, false);
    srv.cmd("time set 6000");
    villager_summon(&mut srv, 2, 3);
    villager_summon(&mut srv, 4, 3);
    summon(&mut srv, "zombie", 4.0, 201.0, 6.0);
    summon(&mut srv, "cow", 1.0, 201.0, 0.0);
    let violation = run_checked(&mut srv, 600, FLOOR_Y + JUMP_APEX, f64::INFINITY);
    assert!(violation.is_none(), "{}", violation.unwrap_or_default());
}

#[test]
fn sealed_room_keeps_woken_villagers_in() {
    // Beds (9/16 tall) inside a 3-high sealed room. The villagers sleep, wake
    // and then flee a live zombie. Waking places the body at the bed's dismount
    // spot; the body must not be put through the roof.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -8.5, 201.0, -8.5);
    c.sync(&mut srv, 4);
    room(&mut srv, 203, true);
    for x in [2, 4, 6] {
        bed(&mut srv, x);
    }
    for x in [2, 4, 6] {
        villager_summon(&mut srv, x, 3);
    }
    srv.cmd("time set 13000");
    srv.tick_n(300);
    srv.cmd("time set 6000");
    summon(&mut srv, "zombie", 4.0, 201.0, 6.0);
    let violation = run_checked(&mut srv, 600, f64::INFINITY, 204.0);
    assert!(violation.is_none(), "{}", violation.unwrap_or_default());
}
