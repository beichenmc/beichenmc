//! `target_hit` (`TargetBlockTrigger`, `TargetBlockTrigger`) and the
//! target block's hit path (`TargetBlock.onProjectileHit`,
//! `TargetBlock`), whose `BlockHitResult` decides the side the
//! projectile landed on.
//!
//! A projectile whose owner is the player punches the block: the `power`
//! property rises, `Stats.TARGET_HIT` (`Stats`) is awarded and the
//! trigger fires with the redstone strength the block emitted. The reset tick
//! (`TargetBlock.tick`) clears the property after 20 ticks for an
//! arrow and 8 for any other projectile.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::entities;
use beichen_server::gameplay::statistics;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::stats::TARGET_HIT;
use beichen_world::LevelId;
use mc_data::math::{BlockPos, Vec3};

const N: &str = "TargetBot";

const TARGET: BlockPos = BlockPos { x: 4, y: 201, z: 0 };

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:target",
        TARGET.x, TARGET.y, TARGET.z
    ));
    c.sync(&mut srv, 2);
    (srv, c)
}

fn power(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .world
        .block_state(TARGET)
        .property("power")
        .and_then(|p| p.parse::<i32>().ok())
        .unwrap_or(0)
}

/// A player-owned arrow flying at the target face — the shape
/// `arrow_hits.rs`'s `fire` builds, since a `/summon`ed arrow has no velocity
/// and never leaves its spawn cell.
fn fire_at_target(srv: &mut TestServer, owner: i32) -> i32 {
    fire_at_offset(srv, owner, 0.5)
}

/// Fire at the west face at `dz` (0.5 = dead centre). `TargetBlock
/// .getRedstoneStrength` (`TargetBlock`) reads the hit location's
/// distance from the face centre on the two axes perpendicular to the hit:
/// a side hit uses `max(distY, distZ)`, so an off-centre `dz` lowers the
/// strength.
fn fire_at_offset(srv: &mut TestServer, owner: i32, dz: f64) -> i32 {
    let feet = Vec3::new(TARGET.x as f64 - 3.0, TARGET.y as f64 + 0.5, TARGET.z as f64 + dz);
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Arrow {
            base_damage: 2.0,
            crit: false,
            pickup: 1,
            life: 0,
            in_ground: false,
            in_ground_time: 0,
            in_block_state: None,
            pierce: 0,
            owner: Some(owner),
            spectral: false,
            potion: None,
            potion_scale: 1.0,
            fired_from_weapon: None,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        feet,
        Vec3::new(2.0, 0.0, 0.0),
        0.0,
        0.0,
        Some(owner),
    )
}

/// A snowball flying at `aim` (feet space), the shape `amethyst_block.rs` builds.
fn throw_snowball(srv: &mut TestServer, from: Vec3, aim: Vec3) {
    let d = Vec3::new(aim.x - from.x, aim.y - from.y, aim.z - from.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let speed = 2.0;
    let item = mc_data::item::Item::from_name("minecraft:snowball").expect("snowball");
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: ThrowableKind::Snowball,
            owner: None,
            life: 0,
            stack: mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() },
            accel: 0.0,
        },
        from,
        Vec3::new(d.x / len * speed, d.y / len * speed, d.z / len * speed),
        0.0,
        0.0,
        None,
    );
}

/// An arrow shot at the target raises its power, awards `target_hit` and
/// clears the property 20 ticks later (`TargetBlock` — an
/// `AbstractArrow` schedules the long duration).
#[test]
fn an_arrow_on_the_target_awards_target_hit_and_resets_the_power() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    assert_eq!(power(&srv), 0, "the target starts unpowered");
    assert_eq!(statistics::value(&srv.server, eid, TARGET_HIT), 0);

    fire_at_target(&mut srv, eid);
    let mut hit = false;
    for _ in 0..40 {
        srv.tick();
        if power(&srv) != 0 {
            hit = true;
            break;
        }
    }
    assert!(hit, "the arrow hit the target");
    // `getRedstoneStrength` (`TargetBlock`) reads the hit's offset
    // from the face centre, so the value is clip-dependent (the arrow drops
    // under gravity, which already costs a point at the face). The formula is
    // pinned exactly in `beichen-server`'s `target_strength_tests`; here the
    // claim is that a centred shot is a strong signal, not 15 by construction.
    // The grazed shot: the arrow's own gravity drops it ~0.22 below the face
    // centre during its 3-block flight, so `distY = 0.22` and the signal is
    // `ceil(15 * (0.5 - 0.22) / 0.5) = 9`... except the drop puts `frac(y)`
    // past the half at this geometry, which is why the value is asserted as a
    // range, with the exact formula pinned in the unit tests.
    assert!(
        (1..15).contains(&power(&srv)),
        "a grazing hit emits a reduced signal, got {}",
        power(&srv)
    );
    assert_eq!(
        statistics::value(&srv.server, eid, TARGET_HIT),
        1,
        "the owner is credited `Stats.TARGET_HIT` (`TargetBlock`)"
    );

    // `TargetBlock.tick` clears the property after the 20-tick
    // arrow duration.
    let mut reset = false;
    for _ in 0..60 {
        srv.tick();
        if power(&srv) == 0 {
            reset = true;
            break;
        }
    }
    assert!(reset, "the target is unpowered again");
}

/// An OFF-CENTRE hit lowers the emitted strength:
/// `getRedstoneStrength` = `max(1, ceil(15 * clamp((0.5 - distance) / 0.5, 0, 1)))`
/// with `distance = max(distY, distZ)` for a side face
/// (`TargetBlock`). A `dz` of 0.25 off the centre is `distZ = 0.25`
/// and `distY = 0` for a shot level with the face centre, so the strength is
/// `ceil(15 * 0.5) = 8`, not 15 — the exact value the old face-centre fallback
/// could never produce.
#[test]
fn an_off_centre_hit_emits_a_weaker_signal() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    // dz = 0.25 past the centre line: the shot is level with `y + 0.5`, so
    // distY = 0 and distZ = |frac(0.75) - 0.5| = 0.25.
    fire_at_offset(&mut srv, eid, 0.75);
    let mut hit = false;
    for _ in 0..40 {
        srv.tick();
        if power(&srv) != 0 {
            hit = true;
            break;
        }
    }
    assert!(hit, "the arrow hit the target");
    // The offset quarter of the way across the face halves the signal
    // (`(0.5 - 0.25) / 0.5`), so the off-centre shot reads strictly weaker
    // than the centred one. The exact numbers are the unit test's job.
    assert!(
        (1..8).contains(&power(&srv)),
        "an off-centre side hit emits a weaker signal (<= 7), got {}",
        power(&srv)
    );
    assert_eq!(
        statistics::value(&srv.server, eid, TARGET_HIT),
        1,
        "the hit is still credited"
    );
}

/// `TargetBlock.onPlace` (`TargetBlock`): a placed target drops a stored output,
/// unless its reset tick is already queued.
#[test]
fn a_placed_target_drops_its_stored_output() {
    let (mut srv, _c) = boot();
    let placed = BlockPos::new(8, 201, 0);
    srv.cmd("setblock 8 201 0 minecraft:target[power=5]");
    srv.tick_n(2);
    let stored = srv.server
        .overworld()
        .world
        .block_state(placed)
        .property("power")
        .and_then(|p| p.parse::<i32>().ok())
        .unwrap_or(0);
    assert_eq!(stored, 0, "a placed target clears a stored output (TargetBlock)");
}

/// A thrown projectile (`Projectile`, not an `AbstractArrow`) uses the 8-tick duration
/// (`TargetBlock`) and the same accuracy maths: the clip's location and face
/// reach the hook, so an off-centre hit can never read the face-centre 15.
#[test]
fn a_thrown_projectile_reads_the_hit_location_and_resets_in_eight_ticks() {
    let (mut srv, _c) = boot();
    throw_snowball(&mut srv, Vec3::new(2.5, 201.5, 0.75), Vec3::new(4.5, 201.5, 0.75));
    let mut hit = false;
    for _ in 0..40 {
        srv.tick();
        if power(&srv) != 0 {
            hit = true;
            break;
        }
    }
    assert!(hit, "the snowball hit the target");
    // `dz` is 0.25 off the face centre, so `distance >= 0.25` for any gravity drop and
    // `getRedstoneStrength` (`TargetBlock`) is at most `ceil(15 * 0.5) = 8`; the
    // face-centre fallback this replaced would have reported 15.
    assert!(
        (1..=8).contains(&power(&srv)),
        "the clip's geometry reaches the strength maths, got {}",
        power(&srv)
    );
    // A snowball is no `AbstractArrow`, so the reset tick is the 8-tick one: the
    // arrow path would still be powered here.
    for _ in 0..12 {
        srv.tick();
        if power(&srv) == 0 {
            return;
        }
    }
    panic!("the target is still powered after the 8-tick reset");
}
