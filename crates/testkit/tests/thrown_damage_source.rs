//! A snowball hit names its thrower as the damage's causing entity.
//!
//! `Snowball.onHitEntity` hurts with `damageSources().thrown(this, owner)` (`Snowball`):
//! the causing entity is the owner, so the death message and the kill credit name the thrower. A
//! snowball does 3 damage to a blaze (`Snowball`), which is the victim used here.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;

const THROWER: &str = "ThrowSrc";
const FEET_Y: f64 = 201.0;

#[test]
fn snowball_hit_names_the_thrower_as_the_causing_entity() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, THROWER);
    srv.tp(THROWER, -2.0, FEET_Y, 0.5);
    c.sync(&mut srv, 8);

    let blaze = srv.summon("blaze", 0.5, FEET_Y, 0.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    let owner = srv.eid(THROWER);
    let item = mc_data::item::Item::from_name("minecraft:snowball").expect("snowball");
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: ThrowableKind::Snowball,
            owner: Some(owner),
            life: 0,
            stack: ItemStack { item, count: 1, patch: Default::default() },
            accel: 0.0,
        },
        Vec3::new(0.0, FEET_Y + 1.0, 0.5),
        Vec3::new(0.3, 0.0, 0.0),
        0.0,
        0.0,
        Some(owner),
    );

    c.until(&mut srv, "damage_event for the blaze", 300, |c| {
        c.damage_events().iter().any(|d| d.entity_id == blaze)
    });
    let events = c.damage_events();
    let hit = events.iter().find(|d| d.entity_id == blaze).expect("damage_event");
    assert_eq!(
        hit.source_cause_id, owner,
        "Snowball hurts with thrown(this, owner): the thrower is the causing entity, got {}",
        hit.source_cause_id
    );
}
