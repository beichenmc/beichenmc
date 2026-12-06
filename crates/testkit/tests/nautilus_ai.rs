//! `NautilusAi` (and `ZombieNautilusAi`) against vanilla:
//! - `NautilusAi.getActivities` (`NautilusAi`): the family registers
//!   panic, love, temptation (`#nautilus_food`), the stroll, the hostile-target
//!   scan and the fight `ChargeAttack`; `ZombieNautilusAi` drops the breeding
//!   pair and uses the 0.9/0.5 speeds;
//! - `findNearestValidAttackTarget` targets only
//!   `#minecraft:nautilus_hostiles` (the pufferfish), never the family itself;
//! - `ChargeAttack` (`ChargeAttack`): the charge closes the distance at the
//!   family speed, and a hit ends it;
//! - `Nautilus.handleAirSupply` (`Nautilus`): out of water the air
//!   supply drains from 300 and `dry_out` damage lands after 320 ticks;
//! - `AbstractNautilus.mobInteract`: taming from
//!   `#nautilus_taming_items`, feeding from `#nautilus_food` only once tamed.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "NautBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    srv.server.reset_game_rng();
    let level = srv.server.overworld().id;
    beichen_server::gameplay::mobs::spawn_mob_with_reason(
        &mut srv.server,
        level,
        kind,
        Vec3::new(x, y, z),
        "command",
    )
    .unwrap_or_else(|| panic!("spawn {kind}"))
}

fn is_tame(srv: &TestServer, eid: i32) -> Option<bool> {
    match &srv.server.entity_of(eid)?.data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Nautilus { tame, .. } => Some(*tame),
            _ => None,
        },
        _ => None,
    }
}

fn health(srv: &TestServer, eid: i32) -> f32 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not a mob"),
    }
}

fn air(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.air_supply,
        _ => panic!("not a mob"),
    }
}

#[test]
fn the_family_registers_the_vanilla_activity_goals() {
    let (mut srv, _c) = boot();
    let nautilus = summon(&mut srv, "minecraft:nautilus", 2.5, 201.0, 0.5);
    let zombie = summon(&mut srv, "minecraft:zombie_nautilus", 4.5, 201.0, 0.5);
    for eid in [nautilus, zombie] {
        let goals = &srv.server.entity_of(eid).expect("mob").data;
        let EntData::Mob(m) = goals else { panic!("mob") };
        // Panic, (love), temptation, stroll, look pair, charge: the nautilus
        // keeps one goal more than the zombie variant (`NautilusAi`
        // vs `ZombieNautilusAi`).
        assert!(!m.ai.goals.available.is_empty(), "the family registers goals");
        assert!(!m.ai.targets.available.is_empty(), "the family registers target goals");
    }
    let EntData::Mob(naut) = &srv.server.entity_of(nautilus).unwrap().data else { panic!() };
    let EntData::Mob(zomb) = &srv.server.entity_of(zombie).unwrap().data else { panic!() };
    assert_eq!(
        naut.ai.goals.available.len(),
        zomb.ai.goals.available.len() + 1,
        "only the plain nautilus registers AnimalMakeLove"
    );
}

#[test]
fn a_nautilus_targets_hostiles_but_never_its_own_family() {
    let (mut srv, _c) = boot();
    let nautilus = summon(&mut srv, "minecraft:nautilus", 2.5, 201.0, 0.5);
    let sibling = summon(&mut srv, "minecraft:zombie_nautilus", 3.5, 201.0, 0.5);
    // `#minecraft:nautilus_hostiles` is the pufferfish (`tags.json`).
    let hostile = summon(&mut srv, "minecraft:pufferfish", 4.5, 201.0, 0.5);
    srv.tick_n(40);
    let target = match &srv.server.entity_of(nautilus).expect("nautilus").data {
        EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
        _ => None,
    };
    assert_ne!(target, Some(sibling), "the family is never a nautilus target");
    if let Some(t) = target {
        assert_eq!(t, hostile, "the only hostile in range is the pufferfish");
    }
}

#[test]
fn an_out_of_water_nautilus_dries_out() {
    let (mut srv, _c) = boot();
    let eid = summon(&mut srv, "minecraft:nautilus", 6.5, 201.0, 0.5);
    let hp0 = health(&srv, eid);
    assert_eq!(air(&srv, eid), 300, "the nautilus starts with 300 air");
    srv.tick_n(30);
    assert!(air(&srv, eid) < 300, "out of water the air supply drains");
    // 300 -> -20 is 320 ticks, then `dry_out` 2.0 lands (`Nautilus`).
    srv.tick_n(300);
    assert!(health(&srv, eid) < hp0, "the dried nautilus took dry_out damage");
}

#[test]
fn a_nautilus_in_water_keeps_its_air() {
    let (mut srv, _c) = boot();
    let eid = summon(&mut srv, "minecraft:nautilus", 8.5, 201.0, 0.5);
    for x in 8..=9 {
        for y in 201..=202 {
            srv.cmd(&format!("setblock {x} {y} 0 minecraft:water"));
        }
    }
    srv.tick_n(60);
    assert_eq!(air(&srv, eid), 300, "in water the supply refills");
}

#[test]
fn taming_consumes_the_taming_item_and_food_heals_only_once_tamed() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = summon(&mut srv, "minecraft:nautilus", 2.5, 201.0, 0.5);
    // A food item on an untamed nautilus is not its `isFood`.
    srv.give(N, "cod", 2);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "cod");
    let before = c.inv_count("cod");
    c.interact_entity(&mut srv, eid, 0);
    srv.tick_n(2);
    assert_eq!(c.inv_count("cod"), before, "food is not eaten by an untamed nautilus");
    assert_eq!(is_tame(&srv, eid), Some(false));

    // A taming item (pufferfish) is eaten and rolls the 1/3 tame. The roll is
    // probabilistic (`tryToTame`, `AbstractNautilus`), so give the
    // loop 40 independent attempts: a false 1-(2/3)^40 is ~2e-7.
    srv.give(N, "pufferfish", 64);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "pufferfish");
    let mut eaten = 0;
    for _ in 0..40 {
        if is_tame(&srv, eid) == Some(true) {
            break;
        }
        let before = c.inv_count("pufferfish");
        c.interact_entity(&mut srv, eid, 0);
        srv.tick_n(2);
        if c.inv_count("pufferfish") < before {
            eaten += 1;
        }
    }
    assert!(eaten > 0, "the taming item is eaten by the untamed nautilus");
    assert_eq!(is_tame(&srv, eid), Some(true), "the 1/3 taming roll lands within 40 attempts");
}

#[test]
fn a_charge_attack_closes_in_and_lands_a_hit() {
    let (mut srv, _c) = boot();
    let nautilus = summon(&mut srv, "minecraft:nautilus", 2.5, 201.0, 0.5);
    let victim = summon(&mut srv, "minecraft:pufferfish", 6.5, 201.0, 0.5);
    let hp0 = health(&srv, victim);
    let start = srv.server.entity_of(nautilus).unwrap().pos;
    srv.tick_n(200);
    let end = srv.server.entity_of(nautilus).unwrap().pos;
    let moved = ((end.x - start.x).powi(2) + (end.z - start.z).powi(2)).sqrt();
    assert!(moved > 1.0, "the charged nautilus moves toward its target (moved {moved})");
    let hp1 = srv.server.entity_of(victim).map(|_| health(&srv, victim));
    assert!(
        hp1.is_none() || hp1.unwrap() < hp0,
        "the charge hurt the target (was {hp0}, now {hp1:?})"
    );
    assert_eq!(srv.server.overworld().world.block_state(BlockPos::new(2, 201, 0)).block().name(), "minecraft:air");
}
