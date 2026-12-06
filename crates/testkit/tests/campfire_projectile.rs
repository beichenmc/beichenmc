//! `CampfireBlock.onProjectileHit` (`CampfireBlock`): a projectile that is on fire, and may interact
//! with the block, lights an unlit, unwaterlogged campfire. A cold projectile leaves it unlit.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

const N: &str = "CampfireBot";
/// The unlit campfire's cell.
const FIRE: BlockPos = BlockPos::new(10, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn lit(srv: &TestServer) -> Option<String> {
    srv.server
        .overworld()
        .world
        .block_state(FIRE)
        .property("lit")
        .map(str::to_string)
}

/// Throw a snowball from `from` towards `aim` (the candle test's helper).
fn throw_snowball(srv: &mut TestServer, from: Vec3, aim: Vec3) -> i32 {
    let d = Vec3::new(aim.x - from.x, aim.y - from.y, aim.z - from.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let speed = 1.5;
    let item = Item::from_name("minecraft:snowball").expect("snowball");
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: ThrowableKind::Snowball,
            owner: None,
            life: 0,
            stack: ItemStack { item, count: 1, patch: Default::default() },
            accel: 0.0,
        },
        from,
        Vec3::new(d.x / len * speed, d.y / len * speed, d.z / len * speed),
        0.0,
        0.0,
        None,
    )
}

fn throw_at_fire(srv: &mut TestServer) -> i32 {
    throw_snowball(
        srv,
        Vec3::new(FIRE.x as f64 + 0.5, 201.25, FIRE.z as f64 - 1.5),
        Vec3::new(FIRE.x as f64 + 0.5, 201.25, FIRE.z as f64 + 0.5),
    )
}

#[test]
fn fire_projectile_lights_the_unlit_campfire() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("setblock {} {} {} minecraft:campfire[lit=false]", FIRE.x, FIRE.y, FIRE.z));
    c.sync(&mut srv, 2);
    assert_eq!(lit(&srv).as_deref(), Some("false"), "the campfire starts unlit");

    // A cold snowball is a no-op: `onProjectileHit` gates on `projectile.isOnFire()`.
    throw_at_fire(&mut srv);
    srv.tick_n(6);
    c.sync(&mut srv, 2);
    assert_eq!(lit(&srv).as_deref(), Some("false"), "a cold projectile leaves the campfire unlit");

    // An on-fire projectile lights it with `setBlock(pos, state.setValue(LIT, true), 11)`.
    let eid = throw_at_fire(&mut srv);
    srv.server.entity_of_mut(eid).expect("snowball").remaining_fire_ticks = 40;
    srv.tick_n(6);
    c.sync(&mut srv, 2);
    assert_eq!(lit(&srv).as_deref(), Some("true"), "a burning projectile lights the campfire");
}
