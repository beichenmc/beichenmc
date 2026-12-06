//! Entity fluid pushing (`Entity.updateFluidInteraction`, `Entity`;
//! `EntityFluidInteraction`; `FlowingFluid.getFlow`, `FlowingFluid`).
//!
//! The flow line runs along +x: a water source at x=20 and flowing water (level 4)
//! at x=21, both at y=201. Each flowing cell's flow points away from the higher
//! neighbour, so the flow here is +x. Entities in the water gain a +x velocity
//! impulse each tick (the water scale 0.014 for `WATER`), with no z component.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "FluidPushT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.cmd("setblock 20 201 0 minecraft:water");
    srv.cmd("setblock 21 201 0 minecraft:water[level=4]");
    (srv, c)
}

fn only_kind(srv: &TestServer, kind: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("a {kind}"))
}

fn vel(srv: &TestServer, eid: i32) -> (f64, f64, f64) {
    let v = srv.server.entity_of(eid).expect("entity").vel;
    (v.x, v.y, v.z)
}

/// An item in flowing water picks up the +x current each tick (`updateFluidInteraction`
/// runs before the move) and no z drift.
#[test]
fn an_item_in_flowing_water_drifts_along_the_flow() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:item 21.5 201.3 0.5 {Item:{id:\"minecraft:stone\",count:1}}");
    c.sync(&mut srv, 2);
    let eid = only_kind(&srv, "minecraft:item");
    srv.tick();
    let (vx, _, vz) = vel(&srv, eid);
    assert!(vx > 0.0, "the item drifts along +x with the flow: vx {vx}");
    assert!(vz.abs() < 1e-9, "no z component on a straight flow: vz {vz}");
}

/// A cow (`isPushedByFluid` defaults to true) in flowing water is pushed the same way.
#[test]
fn a_mob_in_flowing_water_is_pushed_along_the_flow() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:cow 21.5 201.0 0.5 {NoAI:1b}");
    c.sync(&mut srv, 2);
    let eid = only_kind(&srv, "minecraft:cow");
    srv.tick();
    let (vx, _, vz) = vel(&srv, eid);
    assert!(vx > 0.0, "the cow drifts along +x: vx {vx}");
    assert!(vz.abs() < 1e-9, "no z component: vz {vz}");
}

/// A squid overrides `isPushedByFluid` to false (`AgeableWaterCreature`), so the
/// current never pushes it.
#[test]
fn a_squid_is_not_pushed_by_the_current() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:squid 21.5 201.5 0.5 {NoAI:1b}");
    c.sync(&mut srv, 2);
    let eid = only_kind(&srv, "minecraft:squid");
    srv.tick();
    let (vx, _, _) = vel(&srv, eid);
    assert!(vx.abs() < 1e-9, "a squid is not pushed by fluid: vx {vx}");
}

/// A boat in flowing water picks up the current (`AbstractBoat.tick` → `Entity.baseTick` →
/// `updateFluidInteraction`) before its own float step, so it drifts along +x.
#[test]
fn a_boat_in_flowing_water_drifts_along_the_flow() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:oak_boat 21.5 201.0 0.5");
    c.sync(&mut srv, 2);
    let eid = only_kind(&srv, "minecraft:oak_boat");
    srv.tick();
    let (vx, _, vz) = vel(&srv, eid);
    assert!(vx > 0.0, "the boat drifts along +x with the flow: vx {vx}");
    assert!(vz.abs() < 1e-9, "no z component on a straight flow: vz {vz}");
}

/// A minecart off rails in flowing water is pushed the same way.
#[test]
fn a_minecart_in_flowing_water_drifts_along_the_flow() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("summon minecraft:minecart 21.5 201.1 0.5 {}");
    assert!(out.contains("Summoned"), "minecart summon: {out}");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, beichen_player::entity::store::EntData::Minecart(_)))
        .map(|e| e.eid)
        .expect("a minecart");
    srv.tick();
    let (vx, _, vz) = vel(&srv, eid);
    assert!(vx > 0.0, "the minecart drifts along +x with the flow: vx {vx}");
    assert!(vz.abs() < 1e-9, "no z component: vz {vz}");
}

/// The same flow line in lava: a lava source at x=20 and flowing lava (level 4) at x=21, overworld (slow) scale.
fn boot_lava() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.cmd("setblock 20 201 0 minecraft:lava");
    srv.cmd("setblock 21 201 0 minecraft:lava[level=4]");
    (srv, c)
}

/// A stationary arrow in flowing lava gains the lava current on its tick (`Entity.updateFluidInteraction` →
/// `applyCurrentTo(LAVA, 0.0023333333333333335)`, Entity). The current is below the stationary floor
/// (`EntityFluidInteraction.CurrentAccumulator.applyTo`, EntityFluidInteraction: an entity whose
/// horizontal motion is under 0.003 gets an impulse of at least 0.0045), so the arrow ends at the floor along +x.
#[test]
fn a_lava_current_pushes_an_arrow_along_the_flow() {
    let (mut srv, mut c) = boot_lava();
    srv.cmd("summon minecraft:arrow 21.5 201.5 0.5 {}");
    c.sync(&mut srv, 2);
    let eid = only_kind(&srv, "minecraft:arrow");
    srv.tick();
    let (vx, _, vz) = vel(&srv, eid);
    assert!((vx - 0.0045).abs() < 1e-9, "the arrow drifts at the stationary floor along +x: vx {vx}");
    assert!(vz.abs() < 1e-9, "no z component on a straight flow: vz {vz}");
}

/// A snowball (a throwable, `ThrowableProjectile.tick` → `super.tick()`) in flowing lava drifts along the flow too.
#[test]
fn a_lava_current_pushes_a_thrown_snowball_along_the_flow() {
    let (mut srv, mut c) = boot_lava();
    srv.cmd("summon minecraft:snowball 21.5 201.5 0.5 {}");
    c.sync(&mut srv, 2);
    let eid = only_kind(&srv, "minecraft:snowball");
    srv.tick();
    let (vx, _, vz) = vel(&srv, eid);
    assert!(vx > 0.0, "the snowball drifts along +x with the lava flow: vx {vx}");
    assert!(vz.abs() < 1e-9, "no z component on a straight flow: vz {vz}");
}

/// A dropped item in flowing lava drifts along the flow (`ItemEntity` is pushed by fluid like any non-player entity).
#[test]
fn a_lava_current_pushes_an_item_along_the_flow() {
    let (mut srv, _c) = boot_lava();
    srv.cmd("summon minecraft:item 21.5 201.3 0.5 {Item:{id:\"minecraft:stone\",count:1}}");
    // Item entities burn up inside lava (ItemEntity health 5, lava damage 4/tick), so read the velocity after one
    // tick instead of letting the sim run.
    srv.tick();
    let eid = only_kind(&srv, "minecraft:item");
    let (vx, _, vz) = vel(&srv, eid);
    assert!(vx > 0.0, "the item drifts along +x with the lava flow: vx {vx}");
    assert!(vz.abs() < 1e-9, "no z component on a straight flow: vz {vz}");
}

/// `ItemEntity.tick` pushes an item along the current twice a tick: in `Entity.baseTick` before its own physics
/// (`Entity`) and again after the move and the friction (`ItemEntity`). The water scale
/// gives `0.014` per push (`EntityFluidInteraction`, a normalised flow). The box stays in the flowing cell,
/// so the second push equals the first, and the x speed after one tick is `0.014 * 0.99 * 0.98 + 0.014`: the fluid
/// buoyancy (`ItemEntity.setFluidMovement`, `ItemEntity`), then the air drag of `0.98` (`Entity.getAirDrag`).
/// With only the baseTick push the speed would stop at `0.014 * 0.99 * 0.98`.
#[test]
fn an_item_in_flowing_water_is_pushed_again_after_its_move() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 20 201 0 minecraft:water");
    srv.cmd("setblock 21 201 0 minecraft:water[level=4]");
    srv.tick_n(2);
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    let level = srv.server.overworld().id;
    let eid = beichen_server::gameplay::entities::spawn_item_entity_exact(
        &mut srv.server,
        level,
        mc_data::math::Vec3::new(21.5, 201.3, 0.5),
        mc_data::math::Vec3::ZERO,
        stack,
    )
    .expect("item");
    let start = srv.server.entity_of(eid).expect("item").pos;
    let world = &srv.server.level(level).world;
    let getter = mc_physics::FnGetter(|p: mc_data::math::BlockPos| world.block_state(p));
    let aabb = mc_data::math::Aabb::new(
        start.x - 0.125,
        start.y - 0.125,
        start.z - 0.125,
        start.x + 0.125,
        start.y + 0.125,
        start.z + 0.125,
    );
    let push = mc_physics::fluid::entity_current_push(mc_data::math::Vec3::ZERO, aabb, &getter, false).x;
    assert!((push - 0.014).abs() < 1e-12, "one push along the flow is 0.014: {push}");

    srv.tick();
    let vx = srv.server.entity_of(eid).expect("item").vel.x;
    let expected = push * 0.99 * 0.98 + push;
    assert!(
        (vx - expected).abs() < 1e-6 * push,
        "the item is pushed after its move as well: vx {vx}, expected {expected}"
    );
}

/// `LavaFluid.entityInside` (`LavaFluid`) reaches an item only when its box crosses the lava's surface on
/// the move (`checkInsideBlocks` → `collidedWithFluid`, `Entity`). A flowing lava cell (level 7, surface
/// `1/9` high) under an item whose box sits above it is overlapped but not crossed: no ignite, no 4 damage.
#[test]
fn an_item_above_a_low_lava_surface_is_not_burned() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 5 201 5 minecraft:lava[level=7]");
    srv.tick_n(2);
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    let level = srv.server.overworld().id;
    let eid = beichen_server::gameplay::entities::spawn_item_entity_exact(
        &mut srv.server,
        level,
        mc_data::math::Vec3::new(5.5, 201.5, 5.5),
        mc_data::math::Vec3::ZERO,
        stack,
    )
    .expect("item");
    srv.tick();
    let e = srv.server.entity_of(eid).expect("item");
    assert!(!e.removed, "the item survives above the surface");
    assert_eq!(e.remaining_fire_ticks, 0, "no lava ignite above the surface");
}

/// The same lava cell with the item's feet inside its surface: the move crosses the fluid box, so the item ignites and
/// takes the 4 lava damage (`Entity.lavaIgnite` 300 ticks, `Entity.lavaHurt`).
#[test]
fn an_item_sinking_into_a_low_lava_surface_is_set_on_fire() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 5 201 5 minecraft:lava[level=7]");
    srv.tick_n(2);
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    let level = srv.server.overworld().id;
    let eid = beichen_server::gameplay::entities::spawn_item_entity_exact(
        &mut srv.server,
        level,
        mc_data::math::Vec3::new(5.5, 201.05, 5.5),
        mc_data::math::Vec3::ZERO,
        stack,
    )
    .expect("item");
    srv.tick();
    let e = srv.server.entity_of(eid).expect("item");
    assert!(e.remaining_fire_ticks >= 299, "lava ignites the item: {}", e.remaining_fire_ticks);
}
