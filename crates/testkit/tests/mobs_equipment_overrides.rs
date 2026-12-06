//! Per-mob `populateDefaultEquipmentSlots` overrides and the spawn enchant pass for
//! the skeleton, wither skeleton, drowned, zombified piglin, vindicator, pillager and
//! vex. A bare-`{id}` summon runs `finalizeSpawn` (`SummonCommand`).

use beichen_player::entity::living::{SLOT_MAINHAND, SLOT_HEAD, SLOT_CHEST, SLOT_LEGS, SLOT_FEET};
use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};
use std::collections::HashSet;

const N: &str = "EquipOverT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    // Night: no undead burning while the test looks at equipment.
    srv.cmd("time set 23000");
    (srv, c)
}

/// Summons one bare `{id}` mob and returns its eid.
fn summon(srv: &mut TestServer, kind: &str, x: f64) -> i32 {
    let before: HashSet<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let x = coord(x);
    let out = srv.cmd(&format!("summon minecraft:{kind} {x} 201.0 0.5"));
    assert!(out.contains("Summoned"), "summon {kind}: {out}");
    let want = format!("minecraft:{kind}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == want)
        .map(|e| e.eid)
        .expect("mob after summon")
}

fn mob(srv: &TestServer, eid: i32) -> &beichen_player::entity::living::MobData {
    match &srv.server.entity_of(eid).expect("entity").data {
        EntData::Mob(m) => m,
        _ => panic!("not a mob"),
    }
}

/// Whether the main hand is empty.
fn main_hand_empty(srv: &TestServer, eid: i32) -> bool {
    mob(srv, eid).living.equipment[SLOT_MAINHAND].is_empty()
}

fn armour_is_empty(srv: &TestServer, eid: i32) -> bool {
    let eq = &mob(srv, eid).living.equipment;
    [SLOT_HEAD, SLOT_CHEST, SLOT_LEGS, SLOT_FEET].iter().all(|&s| eq[s].is_empty())
}

fn is_item(srv: &TestServer, eid: i32, name: &str) -> bool {
    let s = &mob(srv, eid).living.equipment[SLOT_MAINHAND];
    s.item == mc_data::item::Item::from_name(name).expect("item")
}

#[test]
fn skeletons_hold_a_bow_and_wither_skeletons_a_stone_sword() {
    let (mut srv, _c) = boot();
    for i in 0..8 {
        let s = summon(&mut srv, "skeleton", 2.5 + i as f64 * 0.5);
        assert!(is_item(&srv, s, "minecraft:bow"), "skeleton holds a bow");
    }
    let w = summon(&mut srv, "wither_skeleton", 10.5);
    assert!(is_item(&srv, w, "minecraft:stone_sword"), "wither skeleton holds a stone sword");
    assert!(armour_is_empty(&srv, w), "wither skeleton populate has no super armour roll");
}

#[test]
fn vindicators_hold_an_axe_and_pillagers_a_crossbow() {
    let (mut srv, _c) = boot();
    for i in 0..6 {
        let v = summon(&mut srv, "vindicator", 2.5 + i as f64 * 0.5);
        assert!(is_item(&srv, v, "minecraft:iron_axe"), "vindicator holds an iron axe");
        let p = summon(&mut srv, "pillager", 12.5 + i as f64 * 0.5);
        assert!(is_item(&srv, p, "minecraft:crossbow"), "pillager holds a crossbow");
        // The head slot holds the patrol banner for a patrol leader, so only the body armour counts.
        let eq = &mob(&srv, p).living.equipment;
        assert!([SLOT_CHEST, SLOT_LEGS, SLOT_FEET].iter().all(|&s| eq[s].is_empty()), "pillager has no body armour roll");
    }
}

/// `Vex.populateDefaultEquipmentSlots` (`Vex`): an iron sword with drop chance 0.
#[test]
fn vexes_hold_an_iron_sword_that_never_drops() {
    let (mut srv, _c) = boot();
    for i in 0..6 {
        let v = summon(&mut srv, "vex", 2.5 + i as f64 * 0.5);
        assert!(is_item(&srv, v, "minecraft:iron_sword"), "vex holds an iron sword");
        let chance = mob(&srv, v).living.drop_chances[SLOT_MAINHAND];
        assert_eq!(chance, 0.0, "the vex sword never drops");
    }
}

/// `Drowned.populateDefaultEquipmentSlots` (`Drowned`): 10% of drowned hold a
/// trident or fishing rod; the rest hold nothing and wear no armour (no `super`).
/// `ZombifiedPiglin.populateDefaultEquipmentSlots` (`ZombifiedPiglin`): always
/// a golden sword or spear, never iron, no armour.
#[test]
fn drowned_and_zombified_piglins_use_their_own_rolls() {
    let (mut srv, _c) = boot();
    let mut armed = 0;
    for i in 0..60 {
        let d = summon(&mut srv, "drowned", 2.5 + (i % 20) as f64 * 0.4);
        assert!(armour_is_empty(&srv, d), "drowned wear no armour");
        if main_hand_empty(&srv, d) {
            continue;
        }
        armed += 1;
        assert!(
            is_item(&srv, d, "minecraft:trident") || is_item(&srv, d, "minecraft:fishing_rod"),
            "drowned main hand is trident or fishing rod"
        );
    }
    assert!(armed > 0, "some drowned hold a trident or fishing rod out of 60");

    for i in 0..20 {
        let z = summon(&mut srv, "zombified_piglin", 12.5 + i as f64 * 0.4);
        assert!(armour_is_empty(&srv, z), "zombified piglins wear no armour");
        let golden = is_item(&srv, z, "minecraft:golden_sword") || is_item(&srv, z, "minecraft:golden_spear");
        assert!(golden, "zombified piglin holds a golden sword or spear");
    }
}
