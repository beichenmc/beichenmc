//! Thorns on a player-on-player melee hit (`thorns.json`: `chance` 0.15 × level, `damage_entity` into the attacker,
//! `change_item_damage` 2 on the enchanted piece), run by `EnchantmentHelper.doPostAttackEffectsWithItemSourceOnBreak`
//! (`EnchantmentHelper`) against the victim's armour.
//!
//! The victim's armour takes the thorns wear: `ChangeItemDamage.apply` (`ChangeItemDamage`) calls
//! `hurtAndBreak` on the enchanted piece with the victim as owner. The attacker's held weapon takes only its own hit
//! (`hurtEnemy`, one point). The `DamageEntity` hurt (`DamageEntity`) names the victim as the damage
//! source's owner, so the attacker is hurt by the victim.

use std::sync::{Arc, Mutex};

use beichen_server::gameplay::{DamageInfo, EventKind, EventMask, GameMode};
use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::DataComponent;

const A: &str = "ThornAtk";
const V: &str = "ThornVic";
/// The chest piece's flat inventory index (armour occupies flat 5..8, head to feet).
const CHEST: usize = 6;

/// Records every player hurt as `(victim, attacker)` from the damage-context hook.
struct Hurts(Arc<Mutex<Vec<(i32, Option<i32>)>>>);

impl GameMode for Hurts {
    fn listens(&self) -> EventMask {
        EventMask::EMPTY.with(EventKind::DamageCtx)
    }

    fn on_damage_ctx(&mut self, _server: &mut Server, info: &mut DamageInfo) -> bool {
        self.0.lock().unwrap().push((info.victim, info.attacker));
        true
    }
}

/// Attacker holds a diamond sword; the victim wears a thorns-10 diamond chestplate. Both stand on the platform two
/// blocks apart, in melee range.
fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let mut v = FakeClient::connect(&mut srv, V);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 2.5, 201.0, 0.5);
    a.sync(&mut srv, 6);
    v.sync(&mut srv, 6);
    srv.give(A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    srv.cmd(&format!("give {V} minecraft:diamond_chestplate[enchantments={{thorns:10}}] 1"));
    v.sync(&mut srv, 4);
    v.equip_armor(&mut srv, "diamond_chestplate", CHEST as i16);
    v.sync(&mut srv, 4);
    (srv, a, v)
}

/// One full-cooldown sword hit from the attacker on the victim (`combat.rs` `full_hit`).
fn full_hit(srv: &mut TestServer, a: &mut FakeClient, v: &mut FakeClient) {
    a.sync(srv, 15);
    a.look_at(srv, mc_data::math::Vec3 { x: 2.5, y: 202.2, z: 0.5 });
    let veid = srv.eid(V);
    a.attack(srv, veid);
    v.sync(srv, 12);
    a.sync(srv, 4);
}

/// The `damage` component of the stack in flat inventory slot `flat` (0 when the stack has none).
fn damage_at(srv: &mut TestServer, name: &str, flat: usize) -> i32 {
    let stack = srv.player_mut(name).inventory.slots[flat].0.clone().expect("a stack in the slot");
    match stack.patch.get_named("damage") {
        Some(DataComponent::Int(v)) => *v,
        _ => 0,
    }
}

/// The attacker's held flat slot (the selected hotbar slot).
fn attacker_held(srv: &mut TestServer) -> usize {
    36 + srv.player_mut(A).inventory.selected as usize
}

#[test]
fn thorns_wears_the_victims_armour_piece_and_not_the_attackers_weapon() {
    let (mut srv, mut a, mut v) = boot();
    let held = attacker_held(&mut srv);
    let chest_before = damage_at(&mut srv, V, CHEST);
    let sword_before = damage_at(&mut srv, A, held);
    full_hit(&mut srv, &mut a, &mut v);
    let chest_delta = damage_at(&mut srv, V, CHEST) - chest_before;
    let sword_delta = damage_at(&mut srv, A, held) - sword_before;
    // The hit itself wears every armour piece by `max(1, 7 / 4)` = 1 (`LivingEntity.doHurtEquipment`,
    // `LivingEntity`); thorns adds `ChangeItemDamage` 2 to the same piece (`thorns.json`).
    assert_eq!(chest_delta, 1 + 2, "the victim's chestplate takes the hit's 1 and thorns' 2 (ChangeItemDamage)");
    assert_eq!(sword_delta, 1, "the attacker's sword takes only its own hit (hurtEnemy); thorns never wears it");
}

#[test]
fn thorns_hurts_the_attacker_with_the_victim_as_the_damage_owner() {
    let (mut srv, mut a, mut v) = boot();
    let hits = Arc::new(Mutex::new(Vec::new()));
    srv.server.set_game(Box::new(Hurts(hits.clone())));
    full_hit(&mut srv, &mut a, &mut v);
    let (a_eid, v_eid) = (srv.eid(A), srv.eid(V));
    let hits = hits.lock().unwrap().clone();
    assert!(
        hits.contains(&(a_eid, Some(v_eid))),
        "thorns hurts the attacker with the victim as the source owner (DamageEntity, item.owner()); hits: {hits:?}"
    );
    assert!(
        !hits.contains(&(a_eid, Some(a_eid))),
        "the attacker is never the owner of its own thorns damage; hits: {hits:?}"
    );
}
