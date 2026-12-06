//! A melee hit's `damage_event` carries no source position on the wire.
//!
//! `ClientboundDamageEventPacket` encodes `source.sourcePositionRaw()`
//! (`ClientboundDamageEventPacket`), and `DamageSources.playerAttack` /
//! `mobAttack` set no raw position (`DamageSources`). The attacker's
//! position only reaches the shield and knockback math through
//! `getSourcePosition()`, which falls back to the direct entity
//! (`DamageSource`). Ours used to put the attacker's position on the
//! wire too; the shield angle still reads it (`combat::armor_reduces_and_shield_blocks`).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "DmgSrcA";

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.health,
        _ => panic!("not a mob"),
    }
}

#[test]
fn melee_damage_event_sends_no_raw_source_position() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.give(N, "diamond_sword", 1);
    c.hold(&mut srv, "diamond_sword");
    c.sync(&mut srv, 8);

    let eid = srv.summon("zombie", 0.5, 201.0, 2.5, "{NoAI:1b}");
    c.sync(&mut srv, 4);

    // Full attack-strength cooldown, then a sword hit from the player.
    c.sync(&mut srv, 15);
    c.look_at(&mut srv, Vec3::new(0.5, 202.0, 2.5));
    let before = mob_health(&srv, eid);
    c.attack(&mut srv, eid);
    assert!(mob_health(&srv, eid) < before, "the sword hit must land");

    c.until(&mut srv, "damage_event for the zombie", 3000, |c| {
        c.damage_events().iter().any(|d| d.entity_id == eid)
    });
    let events = c.damage_events();
    let hit = events.iter().find(|d| d.entity_id == eid).expect("damage_event");
    assert_eq!(
        hit.source_position, None,
        "playerAttack sets no raw position (DamageSources); the wire must be empty, got {:?}",
        hit.source_position
    );
}
