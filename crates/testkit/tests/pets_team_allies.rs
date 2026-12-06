//! A tamed wolf is allied with its owner and with everything its owner is allied with (`TamableAnimal.considersEntityAsAlly`,
//! `TamableAnimal`), and `TargetingConditions.test` refuses an allied target for a combat search
//! (`TargetingConditions`, `DEFAULT` is `forCombat()`, `TargetingConditions`). With friendly fire on, a
//! teammate can hit the owner's teammate; the pet must not pick that teammate up, either as an owner-hurt-by target
//! (`OwnerHurtByTargetGoal`) or as the owner's last-hurt mob (`OwnerHurtTargetGoal`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{combat, health};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;

const OWNER: &str = "AllyOwner";
const TEAMMATE: &str = "AllyMate";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut owner = FakeClient::connect(&mut srv, OWNER);
    let mut mate = FakeClient::connect(&mut srv, TEAMMATE);
    srv.tp(OWNER, 0.5, 201.0, 0.5);
    srv.tp(TEAMMATE, 2.5, 201.0, 0.5);
    for name in [OWNER, TEAMMATE] {
        srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    }
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("team add Blue");
    srv.cmd(&format!("team join Blue {OWNER}"));
    srv.cmd(&format!("team join Blue {TEAMMATE}"));
    owner.sync(&mut srv, 4);
    mate.sync(&mut srv, 4);
    (srv, owner, mate)
}

/// The owner's uuid as the NBT int array a tamed animal stores (`TamableAnimal.addAdditionalSaveData`).
fn owner_nbt(srv: &TestServer) -> String {
    let u = srv.player(OWNER).identity.uuid.as_u128();
    format!("[I;{},{},{},{}]", (u >> 96) as u32 as i32, (u >> 64) as u32 as i32, (u >> 32) as u32 as i32, u as u32 as i32)
}

fn summon_pet_wolf(srv: &mut TestServer, at: &str, tag: &str) -> i32 {
    let owner = owner_nbt(srv);
    let out = srv.cmd(&format!(
        "summon minecraft:wolf {at} {{Tags:[\"{tag}\"],Tame:1b,Sitting:0b,Owner:{owner}}}"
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

fn target_on(server: &beichen_server::Server, eid: i32) -> Option<i32> {
    server.overworld().entities.iter().find(|e| e.eid == eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
        _ => None,
    })
}

fn target_of(srv: &TestServer, eid: i32) -> Option<i32> {
    target_on(&srv.server, eid)
}

/// Ticks until every chunk in `chunks` is ticking (`World::is_ticking`). A chunk that is only resident runs no entity AI
/// (its promotion to `Full` runs on the IO threads, paced by wall-clock time under load), so a pet standing in it cannot
/// pick a target yet; a fixed tick count would measure the host load instead of the goal.
fn wait_ticking(srv: &mut TestServer, chunks: &[ChunkPos]) {
    let chunks = chunks.to_vec();
    srv.tick_until("the pet's chunks are ticking", 10_000, move |s| {
        chunks.iter().all(|&c| s.overworld().world.is_ticking(c))
    });
}

/// The owner hits its teammate (friendly fire is on: the Blue team allows it). The pet, whose owner is allied with the
/// teammate, does not take the teammate as its target (`OwnerHurtTargetGoal` → `TargetingConditions.test`,
/// `TargetingConditions`); a zombie the owner hits next is the control and is attacked.
#[test]
fn a_pet_does_not_attack_its_owners_teammate_but_does_attack_an_enemy() {
    let (mut srv, _owner_c, _mate_c) = boot();
    let owner = srv.eid(OWNER);
    let mate = srv.eid(TEAMMATE);
    let wolf = summon_pet_wolf(&mut srv, "-1.5 201.0 0.5", "w");
    let enemy = summon_zombie(&mut srv, "6.5 201.0 0.5", "z");
    // The wolf stands at x -1.5, chunk -1, which only the platform's radius-1 load covers: wait until both chunks tick,
    // so the window below measures the goal and not the load.
    wait_ticking(&mut srv, &[ChunkPos::new(-1, 0), ChunkPos::new(0, 0)]);
    srv.player_mut(OWNER).attack_strength_ticks = 100;
    combat::handle_attack(&mut srv.server, owner, mate);
    // Fixed window, long enough for the pet's owner-hurt goal to have run many times, after the chunk is confirmed ticking.
    srv.tick_n(40);
    assert_eq!(target_of(&srv, wolf), None, "the pet does not attack its owner's teammate");

    srv.player_mut(OWNER).attack_strength_ticks = 100;
    combat::handle_attack(&mut srv.server, owner, enemy);
    srv.tick_until("the pet targets the enemy its owner hit", 200, move |s| target_on(s, wolf) == Some(enemy));
}

/// The owner's teammate hits the owner (friendly fire on). `OwnerHurtByTargetGoal` would take the attacker, but the
/// pet is allied with it through the owner (`TamableAnimal.considersEntityAsAlly`), so no target is set.
#[test]
fn a_pet_does_not_retaliate_against_its_owners_teammate() {
    let (mut srv, _owner_c, _mate_c) = boot();
    let owner = srv.eid(OWNER);
    let mate = srv.eid(TEAMMATE);
    let wolf = summon_pet_wolf(&mut srv, "-1.5 201.0 0.5", "w");
    let src = health::mk_simple_source("minecraft:player_attack");
    health::hurt_player_full(&mut srv.server, owner, src, 1.0, None, Some(mate));
    srv.tick_n(3);
    assert_eq!(target_of(&srv, wolf), None, "the pet does not retaliate against its owner's teammate");
}

/// A non-player team's scoreboard name is its UUID (`Entity.getScoreboardName`).
/// The wolf must treat that mob like any other teammate of its owner.
#[test]
fn a_pet_does_not_attack_a_mob_on_its_owners_team() {
    let (mut srv, _owner_c, _mate_c) = boot();
    srv.cmd("time set 18000");
    let owner = srv.eid(OWNER);
    let wolf = summon_pet_wolf(&mut srv, "-1.5 201.0 0.5", "w");
    let ally = summon_zombie(&mut srv, "2.5 201.0 1.5", "ally");
    let name = srv.server.entity_of(ally).expect("the ally zombie").uuid.to_string();
    assert!(srv.server.players.scoreboard.add_member(&name, "Blue"));

    srv.player_mut(OWNER).attack_strength_ticks = 100;
    combat::handle_attack(&mut srv.server, owner, ally);
    srv.tick_n(3);

    assert_eq!(target_of(&srv, wolf), None, "the owner's teammate mob is not a target");
    assert!(srv.server.players.scoreboard.remove_member(&name).is_some());
    srv.tick_n(22);
    srv.player_mut(OWNER).attack_strength_ticks = 100;
    combat::handle_attack(&mut srv.server, owner, ally);
    srv.tick_n(3);
    assert_eq!(target_of(&srv, wolf), Some(ally), "the same mob is a target after leaving the team");
}
