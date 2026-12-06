//! `ServerLevel.tickThunder`'s target selection: the lightning rod gate, the
//! highest living entity under open sky, and the heightmap fallback
//! (`ServerLevel`). The 1-in-100000 strike roll itself is
//! exercised through `tick_thunder` only where the roll can be forced, so the
//! deterministic part — where a bolt WOULD land — is what these pin.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "Thun";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    (srv, c)
}

fn level(srv: &TestServer) -> beichen_server::level::LevelId {
    srv.server.player_level(srv.eid(N))
}

/// No rod, no entity: the bolt lands on the heightmap top of the column.
#[test]
fn a_strike_without_a_rod_or_a_mob_lands_on_the_heightmap() {
    let (mut srv, _c) = boot();
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 205 2 minecraft:air");
    srv.tick_n(2);
    let pos = BlockPos::new(0, 201, 0);
    let lid = level(&srv);
    let target = beichen_server::gameplay::thunder::find_lightning_target_around(
        &mut srv.server,
        lid,
        pos,
    );
    assert_eq!(
        target.y, 201,
        "the target sits on the first air cell above the floor (got {target:?})"
    );
}

/// A lightning rod redirects the strike to the cell above it, and only when it
/// sits one below the column's surface (`findLightningRod`'s POI gate).
#[test]
fn a_lightning_rod_above_the_surface_takes_the_strike() {
    let (mut srv, _c) = boot();
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 210 2 minecraft:air");
    // A rod on the floor: its top is the surface, so the rod cell IS one below.
    srv.cmd("setblock 3 201 0 minecraft:lightning_rod");
    srv.tick_n(2);
    let pos = BlockPos::new(0, 201, 0);
    let lid = level(&srv);
    let target = beichen_server::gameplay::thunder::find_lightning_target_around(
        &mut srv.server,
        lid,
        pos,
    );
    assert_eq!(
        target,
        BlockPos::new(3, 202, 0),
        "the strike lands on the cell ABOVE the rod"
    );
}

/// A buried rod (not one below the surface) is ignored — the POI gate.
#[test]
fn a_buried_rod_does_not_attract_the_strike() {
    let (mut srv, _c) = boot();
    srv.cmd("fill -2 195 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 205 2 minecraft:air");
    srv.cmd("setblock 3 196 0 minecraft:lightning_rod");
    srv.tick_n(2);
    let pos = BlockPos::new(0, 201, 0);
    let lid = level(&srv);
    let target = beichen_server::gameplay::thunder::find_lightning_target_around(
        &mut srv.server,
        lid,
        pos,
    );
    assert_ne!(
        target,
        BlockPos::new(3, 197, 0),
        "a buried rod is not a target (got {target:?})"
    );
}

/// A living entity under open sky in the column is preferred over the
/// heightmap, and it is the entity's block position that gets the bolt.
/// The player is parked outside the search box: a player under open sky is a
/// candidate of its own (`ServerLevel`), so with it inside the box
/// the pick is a coin flip between the two.
#[test]
fn a_mob_under_open_sky_attracts_the_strike() {
    let (mut srv, _c) = boot();
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 205 2 minecraft:air");
    srv.cmd("fill 5 200 5 8 200 8 minecraft:stone");
    srv.tp(N, 6.5, 201.0, 6.5);
    srv.cmd("summon minecraft:zombie 1 201 1 {}");
    srv.tick_n(2);
    let pos = BlockPos::new(0, 201, 0);
    let lid = level(&srv);
    let target = beichen_server::gameplay::thunder::find_lightning_target_around(
        &mut srv.server,
        lid,
        pos,
    );
    assert_eq!(
        target,
        BlockPos::new(1, 201, 1),
        "the zombie's cell is the target (got {target:?})"
    );
}

/// `ServerLevel.findLightningTargetAround` keys a mob on `entity.blockPosition()` (`ServerLevel`),
/// which is the FEET cell (`Entity`). The store keeps the box centre, so a mob whose feet stand on
/// a half block must still be found by its feet cell, not the cell its centre lands in.
#[test]
fn a_mob_attracts_the_strike_by_its_feet_cell_not_its_centre() {
    let (mut srv, _c) = boot();
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 205 2 minecraft:air");
    srv.cmd("fill 5 200 5 8 200 8 minecraft:stone");
    srv.tp(N, 6.5, 201.0, 6.5);
    let eid = srv.summon("zombie", 1.5, 201.0, 1.5, "{}");
    srv.tick_n(2);
    let lid = level(&srv);
    // Raise the feet to 201.5 (a mob on a bottom slab): the centre moves up by the same 0.5.
    srv.server
        .level_mut(lid)
        .entities
        .get_mut(eid)
        .expect("the summoned zombie is in the store")
        .pos
        .y += 0.5;
    let pos = BlockPos::new(0, 201, 0);
    let target = beichen_server::gameplay::thunder::find_lightning_target_around(
        &mut srv.server,
        lid,
        pos,
    );
    assert_eq!(
        target,
        BlockPos::new(1, 201, 1),
        "the feet cell is the target, not the centre's cell (got {target:?})"
    );
}

/// A mob under a roof is NOT a candidate: `canSeeSky(entity.blockPosition())`.
#[test]
fn a_roofed_mob_does_not_attract_the_strike() {
    let (mut srv, _c) = boot();
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 210 2 minecraft:air");
    srv.cmd("fill -3 205 -3 3 205 3 minecraft:stone");
    srv.cmd("summon minecraft:zombie 1 201 1 {}");
    srv.tick_n(2);
    let pos = BlockPos::new(0, 201, 0);
    let lid = level(&srv);
    let target = beichen_server::gameplay::thunder::find_lightning_target_around(
        &mut srv.server,
        lid,
        pos,
    );
    assert_ne!(
        target,
        BlockPos::new(1, 201, 1),
        "a roofed mob is invisible to the strike (got {target:?})"
    );
}

/// `PoiManager.findClosest` applies the surface gate INSIDE the search (`ServerLevel`):
/// a nearer rod whose top is covered fails the gate, and the farther rod that passes it takes the strike.
#[test]
fn a_farther_rod_that_passes_the_surface_gate_takes_the_strike() {
    let (mut srv, _c) = boot();
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 210 2 minecraft:air");
    // The near rod is capped by stone, so its surface sits one cell above it: the gate fails.
    srv.cmd("setblock 1 201 0 minecraft:lightning_rod");
    srv.cmd("setblock 1 202 0 minecraft:stone");
    // The far rod has open sky above it: its top is the surface, so the gate passes.
    srv.cmd("setblock 3 201 0 minecraft:lightning_rod");
    srv.tick_n(2);
    let pos = BlockPos::new(0, 201, 0);
    let lid = level(&srv);
    let target = beichen_server::gameplay::thunder::find_lightning_target_around(
        &mut srv.server,
        lid,
        pos,
    );
    assert_eq!(
        target,
        BlockPos::new(3, 202, 0),
        "the far rod takes the strike (got {target:?})"
    );
}

/// `getEntitiesOfClass(LivingEntity.class, ...)` (`ServerLevel`) includes players, so a
/// player standing under open sky in the column box takes the strike like a mob does.
#[test]
fn a_player_under_open_sky_attracts_the_strike() {
    let (mut srv, _c) = boot();
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 205 2 minecraft:air");
    srv.tp(N, 2.5, 201.0, 2.5);
    srv.tick_n(2);
    let pos = BlockPos::new(0, 201, 0);
    let lid = level(&srv);
    let target = beichen_server::gameplay::thunder::find_lightning_target_around(
        &mut srv.server,
        lid,
        pos,
    );
    assert_eq!(
        target,
        BlockPos::new(2, 201, 2),
        "the player's cell is the target (got {target:?})"
    );
}
