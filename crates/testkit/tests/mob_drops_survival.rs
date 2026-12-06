//! A mob's death loot lands where the mob died: `LivingEntity.dropFromLootTable` →
//! `Entity.spawnAtLocation(level, stack)` (`Entity`), an `ItemEntity` at the
//! entity's FEET in its own level with no scatter and the default pickup delay.
//!
//! The earlier mob-drop tests call `hurt_mob` or `/damage` and only read the item store, so
//! they never saw where the item was. Under the `survival` profile, a player's sword kill
//! spawned the loot at the world origin (`Vec3::ZERO`), roughly 200 blocks below the cow,
//! while the XP orbs spawned at the cow. The client was still told about the items, at the
//! origin. This test kills a cow with a real sword hit and asserts the beef's position and the
//! client's item `add_entity` are both at the cow.

use beichen_testkit::{FakeClient, TestServer};
use beichen_server::entity::store::EntData;
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "CowDrops";

/// `entities/cow` always rolls one `minecraft:beef` (`set_count` 1..3).
const BEEF: &str = "minecraft:beef";

#[test]
fn a_cow_killed_by_a_sword_under_survival_drops_its_beef_at_its_feet() {
    let mut srv = TestServer::with_profile("survival").expect("boot the survival profile");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.give(N, "diamond_sword", 1);
    c.hold(&mut srv, "diamond_sword");
    c.sync(&mut srv, 8);

    // `{NoAI:1b}` keeps the cow where it was summoned, so both full-cooldown hits land there.
    let out = srv.cmd("summon minecraft:cow 0.5 201 2.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon cow failed: {out}");
    srv.tick_n(2);
    let cow = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:cow")
        .map(|e| e.eid)
        .expect("the cow spawned");

    // Diamond sword 7.0 per full hit; cow health 10.0 → the second hit kills.
    for _ in 0..2 {
        c.sync(&mut srv, 15);
        c.look_at(&mut srv, Vec3::new(0.5, 202.0, 2.5));
        c.attack(&mut srv, cow);
    }
    srv.tick_n(2);
    let dead = srv.server.entity_of(cow).is_none_or(|e| e.removed)
        || matches!(&srv.server.entity_of(cow).map(|e| &e.data),
            Some(EntData::Mob(m)) if m.living.dead || m.living.health <= 0.0);
    assert!(dead, "the cow must die from the two sword hits");

    // The beef item entities, in the overworld store, with their spawn-time positions.
    let beef: Vec<i32> = srv
        .item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, .. } if stack.item.name() == BEEF => Some(eid),
            _ => None,
        })
        .collect();
    assert!(!beef.is_empty(), "the cow dropped its beef as item entities");

    // Each beef item is at the cow's feet: the store position is near (0.5, 201, 2.5)...
    for &eid in &beef {
        let pos = srv.server.entity_of(eid).expect("beef item").pos;
        assert!(
            (pos.x - 0.5).abs() < 3.0 && (pos.z - 2.5).abs() < 3.0 && (pos.y - 201.0).abs() < 3.0,
            "beef {eid} dropped at the cow, not elsewhere: {pos:?}"
        );
    }

    // ...and the client was told about it at the kill site (the `add_entity` spawn position is
    // the entity's position at spawn: the feet, no scatter).
    let spawns = c.all::<wp::AddEntity>();
    for &eid in &beef {
        let add = spawns
            .iter()
            .find(|p| p.id == eid)
            .unwrap_or_else(|| panic!("the client gets add_entity for beef {eid}"));
        assert!(
            (add.x - 0.5).abs() < 1.0 && (add.z - 2.5).abs() < 1.0 && (add.y - 201.0).abs() < 1.5,
            "the client sees beef {eid} at the cow, not at {:?}",
            (add.x, add.y, add.z)
        );
    }
}
