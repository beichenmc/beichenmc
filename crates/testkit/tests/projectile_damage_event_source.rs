//! An arrow hit's `damage_event` carries no raw source position.
//!
//! `DamageSources.arrow(arrow, owner)` is `source(type, arrow, owner)` (`DamageSources`), a
//! builder with no explicit position, so `sourcePositionRaw()` is null and `ClientboundDamageEventPacket`
//! (`ClientboundDamageEventPacket`) writes nothing. The arrow is the direct entity; its position is
//! what `getSourcePosition()` falls back to for the shield and knockback (`DamageSource`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const SHOOTER: &str = "ProjSrcShoot";
const FEET_Y: f64 = 201.0;
/// Arrow store centre offset above the feet (`default_half_extents` 0.25).
const ARROW_HALF_Y: f64 = 0.25;

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.health,
        _ => panic!("not a mob"),
    }
}

#[test]
fn arrow_damage_event_sends_no_raw_source_position() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, SHOOTER);
    srv.tp(SHOOTER, -6.5, FEET_Y, 0.5);
    c.sync(&mut srv, 8);

    let eid = srv.summon("zombie", 0.5, FEET_Y, 0.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);
    let owner = srv.eid(SHOOTER);
    let before = mob_health(&srv, eid);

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
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        Vec3::new(-6.5, FEET_Y + ARROW_HALF_Y, 0.5),
        Vec3::new(3.0, 0.0, 0.0),
        0.0,
        0.0,
        Some(owner),
    );

    c.until(&mut srv, "damage_event for the zombie", 300, |c| {
        c.damage_events().iter().any(|d| d.entity_id == eid)
    });
    assert!(mob_health(&srv, eid) < before, "the arrow must hit the zombie");
    let events = c.damage_events();
    let hit = events.iter().find(|d| d.entity_id == eid).expect("damage_event");
    assert_eq!(
        hit.source_position, None,
        "DamageSources.arrow sets no raw position (DamageSources); the wire must be empty, got {:?}",
        hit.source_position
    );
}
