//! Tamed wolves defend their owner (`OwnerHurtByTargetGoal`, `OwnerHurtTargetGoal`,
//! `Wolf`, `Wolf.wantsToAttack` `Wolf`), and a pet ordered to sit does not
//! go to war (`OwnerHurtByTargetGoal.canUse` and `OwnerHurtTargetGoal.canUse` both need
//! `!isOrderedToSit()`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{combat, health};
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "PetDefendT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    (srv, c)
}

/// The owner's uuid as the NBT int array a tamed animal stores (`TamableAnimal.addAdditionalSaveData`).
fn owner_nbt(srv: &TestServer) -> String {
    let u = srv.player(N).identity.uuid.as_u128();
    format!("[I;{},{},{},{}]", (u >> 96) as u32 as i32, (u >> 64) as u32 as i32, (u >> 32) as u32 as i32, u as u32 as i32)
}

/// Summons a tamed wolf owned by the test player at `at`; `sitting` sets the ordered-to-sit flag.
fn summon_pet_wolf(srv: &mut TestServer, at: &str, sitting: bool, tag: &str) -> i32 {
    let owner = owner_nbt(srv);
    let sit = if sitting { "1b" } else { "0b" };
    let out = srv.cmd(&format!(
        "summon minecraft:wolf {at} {{Tags:[\"{tag}\"],Tame:1b,Sitting:{sit},Owner:{owner}}}"
    ));
    assert!(out.contains("Summoned"), "wolf summon: {out}");
    find(srv, "minecraft:wolf", tag)
}

fn summon_zombie(srv: &mut TestServer, at: &str, tag: &str) -> i32 {
    let out = srv.cmd(&format!("summon minecraft:zombie {at} {{Tags:[\"{tag}\"],NoAI:0b}}"));
    assert!(out.contains("Summoned"), "zombie summon: {out}");
    find(srv, "minecraft:zombie", tag)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == kind && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .expect("entity by tag")
}

fn target_of(srv: &TestServer, eid: i32) -> Option<i32> {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
        _ => None,
    })
}

fn sitting_order(srv: &TestServer, eid: i32) -> bool {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid).is_some_and(|e| match &e.data {
        EntData::Mob(m) => matches!(m.variant, MobVariant::Wolf { sitting: true, .. }),
        _ => false,
    })
}

/// A zombie hits the owner: the pet wolf takes the zombie as its target (`OwnerHurtByTargetGoal`).
#[test]
fn a_pet_wolf_takes_the_attacker_of_its_owner() {
    let (mut srv, _c) = boot();
    let owner = srv.eid(N);
    let wolf = summon_pet_wolf(&mut srv, "2.5 201.0 0.5", false, "w");
    let zombie = summon_zombie(&mut srv, "5.5 201.0 0.5", "z");
    let src = health::mk_simple_source("minecraft:mob_attack");
    health::hurt_player_full(&mut srv.server, owner, src, 1.0, None, Some(zombie));
    srv.tick_n(3);
    assert_eq!(target_of(&srv, wolf), Some(zombie), "the pet defends its owner from the zombie");
}

/// The owner hits a zombie: the pet wolf attacks what its owner hit (`OwnerHurtTargetGoal`).
#[test]
fn a_pet_wolf_attacks_what_its_owner_hits() {
    let (mut srv, _c) = boot();
    let owner = srv.eid(N);
    let wolf = summon_pet_wolf(&mut srv, "2.5 201.0 0.5", false, "w");
    let zombie = summon_zombie(&mut srv, "3.5 201.0 0.5", "z");
    srv.player_mut(N).attack_strength_ticks = 100;
    combat::handle_attack(&mut srv.server, owner, zombie);
    srv.tick_n(3);
    assert_eq!(target_of(&srv, wolf), Some(zombie), "the pet attacks the mob its owner hit");
}

/// A pet ordered to sit does not defend its owner (both owner-hurt goals refuse `isOrderedToSit`).
#[test]
fn a_pet_ordered_to_sit_does_not_defend() {
    let (mut srv, _c) = boot();
    let owner = srv.eid(N);
    let wolf = summon_pet_wolf(&mut srv, "2.5 201.0 0.5", true, "w");
    let zombie = summon_zombie(&mut srv, "5.5 201.0 0.5", "z");
    let src = health::mk_simple_source("minecraft:mob_attack");
    health::hurt_player_full(&mut srv.server, owner, src, 1.0, None, Some(zombie));
    srv.tick_n(3);
    assert!(sitting_order(&srv, wolf), "the order to sit is kept");
    assert_eq!(target_of(&srv, wolf), None, "a sitting pet takes no target from its owner");
}
