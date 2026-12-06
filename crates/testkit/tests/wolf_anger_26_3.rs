//! Wolf persistent anger (`Wolf`, `NeutralMob`):
//!
//! - a wolf hit by a player takes it as its target, and that target becomes the persistent anger
//!   target with a 400..=780 tick timer (`PERSISTENT_ANGER_TIME`, `Wolf`);
//! - a wolf that was never hit does not attack a player: its player goal is `isAngryAt`
//!   (`Wolf`);
//! - pack alert: a hurt wolf alerts the wolves near it, which then become angry too
//!   (`HurtByTargetGoal.setAlertOthers`, `Wolf`);
//! - a player who turns creative stops the anger (`NeutralMob`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "WolfAngerT";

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

fn summon_wolf(srv: &mut TestServer, at: &str, tag: &str) -> i32 {
    let out = srv.cmd(&format!("summon minecraft:wolf {at} {{Tags:[\"{tag}\"]}}"));
    assert!(out.contains("Summoned"), "wolf summon: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:wolf" && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .expect("wolf by tag")
}

/// `(target, anger_target, anger_end_time)` of a wolf.
fn anger_of(srv: &TestServer, eid: i32) -> (Option<i32>, Option<i32>, i64) {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("wolf");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    let MobVariant::Wolf { anger_target, anger_end_time, .. } = &m.variant else { panic!("not a wolf") };
    (m.ai.state.target.as_ref().map(|t| t.id), *anger_target, *anger_end_time)
}

fn hit_by_player(srv: &mut TestServer, wolf: i32, player: i32) {
    let src = mk_simple_source("minecraft:player_attack");
    assert!(hurt_mob(&mut srv.server, wolf, &src, 1.0, Some(player)), "the wolf takes the hit");
}

#[test]
fn a_wolf_hit_by_a_player_is_angry_at_it_for_twenty_to_thirty_nine_seconds() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let wolf = summon_wolf(&mut srv, "2.5 201.0 0.5", "w");
    hit_by_player(&mut srv, wolf, player);
    srv.tick_n(3);
    let now = srv.server.overworld().world_ticks.game_time();
    let (target, angry_at, end) = anger_of(&srv, wolf);
    assert_eq!(target, Some(player), "the hurt-by goal targets the attacker");
    assert_eq!(angry_at, Some(player), "the attacker becomes the persistent anger target");
    let remaining = end - now;
    assert!((399..=781).contains(&remaining), "anger lasts 400..=780 ticks, got {remaining}");
}

#[test]
fn a_wolf_that_was_never_hit_does_not_attack_a_nearby_player() {
    let (mut srv, _c) = boot();
    let _ = srv.eid(N);
    let wolf = summon_wolf(&mut srv, "2.5 201.0 0.5", "w");
    srv.tick_n(60);
    let (target, angry_at, _) = anger_of(&srv, wolf);
    assert_eq!(target, None, "a neutral wolf ignores a player in range");
    assert_eq!(angry_at, None);
}

#[test]
fn a_hurt_wolf_alerts_the_wolves_near_it() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let hurt = summon_wolf(&mut srv, "2.5 201.0 0.5", "a");
    let pack = summon_wolf(&mut srv, "3.5 201.0 2.5", "b");
    hit_by_player(&mut srv, hurt, player);
    srv.tick_n(4);
    let (target, angry_at, _) = anger_of(&srv, pack);
    assert_eq!(target, Some(player), "the pack wolf is alerted to the attacker");
    assert_eq!(angry_at, Some(player), "and becomes angry at it");
}

#[test]
fn a_creative_attacker_ends_the_anger() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let wolf = summon_wolf(&mut srv, "2.5 201.0 0.5", "w");
    hit_by_player(&mut srv, wolf, player);
    srv.tick_n(2);
    assert_eq!(anger_of(&srv, wolf).1, Some(player), "angry before the change");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.tick_n(3);
    let (target, angry_at, end) = anger_of(&srv, wolf);
    assert_eq!(angry_at, None, "NeutralMob.stopBeingAngry clears the persistent target");
    assert_eq!(target, None, "and the target");
    assert_eq!(end, -1, "and the end time");
}

/// `angry_at` (`NeutralMob.addPersistentAngerSaveData`, `NeutralMob`): a saved anger target
/// names an online player again after a load, and that player is the one the wolf is angry at.
#[test]
fn a_saved_angry_at_names_the_player_again_after_a_load() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let u = srv.player(N).identity.uuid.as_u128();
    let owner = format!("[I;{},{},{},{}]", (u >> 96) as u32 as i32, (u >> 64) as u32 as i32, (u >> 32) as u32 as i32, u as u32 as i32);
    srv.cmd(&format!(
        "summon minecraft:wolf 2.5 201.0 0.5 {{Tags:[\"w\"],angry_at:{owner},anger_end_time:900000000L}}"
    ));
    let wolf = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:wolf")
        .map(|e| e.eid)
        .expect("wolf");
    // `NearestAttackableTargetGoal` runs on a random interval of 10 (`NearestAttackableTargetGoal`),
    // so the player is picked within a few dozen ticks, not on the first one.
    let mut target = None;
    for _ in 0..200 {
        srv.tick();
        target = anger_of(&srv, wolf).0;
        if target.is_some() {
            break;
        }
    }
    let (_, angry_at, _) = anger_of(&srv, wolf);
    assert_eq!(angry_at, Some(player), "the saved angry_at resolves to the online player");
    assert_eq!(target, Some(player), "and the wolf targets it while angry");
}

/// The anger is written back with its UUID, so a save carries `angry_at` (NeutralMob save data).
#[test]
fn an_angry_wolf_saves_its_angry_at_uuid() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let wolf = summon_wolf(&mut srv, "2.5 201.0 0.5", "w");
    hit_by_player(&mut srv, wolf, player);
    srv.tick_n(2);
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == wolf).expect("wolf");
    let nbt = beichen_player::entity::nbt::entity_to_nbt(e);
    assert!(nbt.get("angry_at").is_some(), "angry_at is saved");
    assert!(nbt.get("anger_end_time").is_some(), "anger_end_time is saved");
}
