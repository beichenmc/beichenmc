//! `Projectile.mayBreak` (`Projectile`) at the block-hit seam:
//! the `canBreakBlockInAdventureMode` owner table (`Projectile`),
//! checked through `ChorusFlowerBlock.onProjectileHit` (`ChorusFlowerBlock`),
//! and `SpeleothemBlock.onProjectileHit` (`SpeleothemBlock`): a
//! `ThrownTrident` moving faster than 0.6 breaks a pointed dripstone.
//!
//! `canBreak` is the item `CAN_BREAK` predicate (`Projectile`), which this
//! port does not model, so the branch that consults it yields false.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

const N: &str = "BreakBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.cmd("gamerule random_tick_speed 0");
    c.sync(&mut srv, 4);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn set_raw(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

/// A chorus flower (age 2) on end_stone at `(0, 201, z)`, the chorus test's layout.
fn chorus_at(srv: &mut TestServer, z: i32) {
    set_raw(srv, BlockPos::new(0, 200, z), named("minecraft:end_stone"));
    let flower = named("minecraft:chorus_flower").with_property("age", "2").unwrap();
    set_raw(srv, BlockPos::new(0, 201, z), flower);
}

/// A tip-up pointed dripstone on stone at `(0, 201, z)`.
fn dripstone_at(srv: &mut TestServer, z: i32) {
    set_raw(srv, BlockPos::new(0, 200, z), named("minecraft:stone"));
    let tip = named("minecraft:pointed_dripstone")
        .with_property("vertical_direction", "up")
        .unwrap()
        .with_property("thickness", "tip")
        .unwrap();
    set_raw(srv, BlockPos::new(0, 201, z), tip);
}

/// A snowball flying from `from` towards `aim`, owned by `owner` (`spawn_entity`'s owner).
fn throw_snowball(srv: &mut TestServer, from: Vec3, aim: Vec3, owner: Option<i32>) -> i32 {
    let d = Vec3::new(aim.x - from.x, aim.y - from.y, aim.z - from.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let speed = 1.5;
    let item = Item::from_name("minecraft:snowball").expect("snowball");
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: ThrowableKind::Snowball,
            owner,
            life: 0,
            stack: ItemStack { item, count: 1, patch: Default::default() },
            accel: 0.0,
        },
        from,
        Vec3::new(d.x / len * speed, d.y / len * speed, d.z / len * speed),
        0.0,
        0.0,
        owner,
    )
}

/// A trident launched with `vel` from `from`, owned by `owner`.
fn throw_trident(srv: &mut TestServer, from: Vec3, vel: Vec3, owner: Option<i32>) -> i32 {
    let item = Item::from_name("minecraft:trident").expect("trident");
    let stack = ItemStack { item, count: 1, patch: Default::default() };
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::new_trident(stack, owner, 0),
        from,
        vel,
        0.0,
        0.0,
        owner,
    )
}

fn zombie_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:zombie")
        .map(|e| e.eid)
        .expect("summoned zombie")
}

/// Fire the snowball at the chorus flower at `z = 3` (the chorus test's line).
fn shoot_chorus(srv: &mut TestServer, c: &mut FakeClient, owner: Option<i32>) {
    throw_snowball(srv, Vec3::new(0.5, 201.5, 1.6), Vec3::new(0.5, 201.58, 3.5), owner);
    c.sync(srv, 8);
}

#[test]
fn survival_player_owned_snowball_breaks_the_chorus_flower() {
    let (mut srv, mut c) = boot();
    chorus_at(&mut srv, 3);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // `canBreakBlockInAdventureMode` (`Projectile`): a survival player owner
    // skips the `canBreak` test, which yields true.
    let owner = srv.eid(N);
    shoot_chorus(&mut srv, &mut c, Some(owner));
    assert_eq!(state_at(&srv, BlockPos::new(0, 201, 3)).block().name(), "minecraft:air");
}

#[test]
fn adventure_player_owned_snowball_keeps_the_chorus_flower() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("gamemode adventure {N}"));
    c.sync(&mut srv, 4);
    assert_eq!(srv.player(N).gamemode, 2, "the player is in adventure mode");
    chorus_at(&mut srv, 3);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // An adventure player owner runs the `canBreak` branch (`Projectile`),
    // which is false with no `canBreak` predicate.
    let owner = srv.eid(N);
    shoot_chorus(&mut srv, &mut c, Some(owner));
    assert_eq!(
        state_at(&srv, BlockPos::new(0, 201, 3)).block().name(),
        "minecraft:chorus_flower",
        "an adventure-mode owner's snowball does not break the flower"
    );
}

#[test]
fn mob_owned_snowball_keeps_the_chorus_flower() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:zombie 0 201 8 {NoAI:1b}");
    c.sync(&mut srv, 2);
    chorus_at(&mut srv, 3);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // A non-player owner: `mayInteract` is gated on `mob_griefing` (`Projectile`,
    // on by default), and `canBreakBlockInAdventureMode` takes the `canBreak` branch
    // (`Projectile`), which is false.
    let owner = zombie_eid(&srv);
    shoot_chorus(&mut srv, &mut c, Some(owner));
    assert_eq!(
        state_at(&srv, BlockPos::new(0, 201, 3)).block().name(),
        "minecraft:chorus_flower",
        "a mob-owned snowball does not break the flower"
    );
}

#[test]
fn fast_trident_breaks_pointed_dripstone_and_a_slow_one_does_not() {
    let (mut srv, mut c) = boot();
    dripstone_at(&mut srv, 3);
    dripstone_at(&mut srv, -3);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // `SpeleothemBlock`: a `ThrownTrident` whose `deltaMovement.length()` exceeds
    // 0.6 breaks the tip. Launch speed 2.5 stays above 0.6 for the hit tick.
    throw_trident(&mut srv, Vec3::new(0.5, 201.5, 1.6), Vec3::new(0.0, 0.0, 2.5), None);
    c.sync(&mut srv, 8);
    assert_eq!(
        state_at(&srv, BlockPos::new(0, 201, 3)).block().name(),
        "minecraft:air",
        "a fast trident breaks the dripstone"
    );

    // Speed 0.5 is below the threshold, so the tip stands.
    throw_trident(&mut srv, Vec3::new(0.5, 201.5, -1.6), Vec3::new(0.0, 0.0, -0.5), None);
    c.sync(&mut srv, 12);
    assert_eq!(
        state_at(&srv, BlockPos::new(0, 201, -3)).block().name(),
        "minecraft:pointed_dripstone",
        "a trident at or below 0.6 blocks/tick leaves the dripstone"
    );
}
