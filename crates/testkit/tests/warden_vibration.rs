//! The warden's vibration listener (`Warden.VibrationUser`, `Warden`)
//! and the 120-tick darkness pulse (`Warden`).
//!
//! The warden hears only vibrations: a game event within its 16-block listener
//! radius, after `VibrationSystem`'s travel time, anger the source (`increaseAngerAt`,
//! 35) and arm the 40-tick `VIBRATION_COOLDOWN` (`Warden`). A player standing
//! near it does not anger it (no proximity hearing).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::gameplay::mobs::warden;
use beichen_server::level::LevelId;
use beichen_testkit::{coord, FakeClient, TestServer};
use beichen_world::game_event::{center_of, GameEvent, GameEventCtx};
use beichen_world::LevelAccess as _;
use mc_ai::brain::{Brain, MemoryModuleType};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "VibeBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    for eid in srv.server.overworld().entities.eids() {
        srv.server.remove_entity(eid);
    }
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -12.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.server.core.config.difficulty = "normal".to_string();
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

fn summon_at(srv: &mut TestServer, x: f64) -> i32 {
    let x = coord(x);
    let out = srv.cmd(&format!("summon minecraft:warden {x} 201.0 0.5"));
    assert!(out.contains("Summoned"), "warden summon: {out}");
    warden_of(srv).expect("the summoned warden")
}

fn warden_of(srv: &TestServer) -> Option<i32> {
    srv.server.overworld().entities.eids().into_iter().find(|&eid| {
        matches!(
            srv.server.entity_of(eid).map(|e| &e.data),
            Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Warden { .. })
        )
    })
}

fn brain(srv: &TestServer, eid: i32) -> &Brain {
    match &srv.server.entity_of(eid).expect("warden").data {
        EntData::Mob(m) => m.ai.brain.as_ref().expect("warden brain"),
        _ => panic!("not a mob"),
    }
}

/// Posts `STEP` at `at` from the player `N` (the frequency-1 event, sourced).
fn post_step_from_player(srv: &mut TestServer, at: BlockPos) {
    let player = srv.eid(N);
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.game_event(GameEvent::STEP, center_of(at), GameEventCtx::of_source(Some(player)));
}

/// The warden's active anger (`Warden.getActiveAnger`): the brain target's own
/// anger, else the highest suspect's.
fn anger(srv: &TestServer, eid: i32) -> i32 {
    warden::active_anger(&srv.server, eid)
}

/// A step at (10.5, 201.5, 0.5) is 4 blocks from the warden's eye (14.5): inside
/// the 16-block listener radius. After the travel time the warden receives it:
/// the player is angered (`increaseAngerAt`, 35) and the cooldown is armed.
#[test]
fn step_within_the_listener_radius_angers_the_warden() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon_at(&mut srv, 14.5);
    srv.tick_n(2);
    assert_eq!(anger(&srv, eid), 0, "no anger before any vibration");
    post_step_from_player(&mut srv, BlockPos::new(10, 201, 0));
    srv.tick_n(12);
    let a = anger(&srv, eid);
    assert!((30..80).contains(&a), "one vibration angers the player by 35 (got {a})");
    assert!(brain(&srv, eid).has_memory(MemoryModuleType::VibrationCooldown));
}

/// A step next to the player, 27 blocks from the warden, is past the listener's
/// 16-block radius: nothing is heard.
#[test]
fn step_outside_the_listener_radius_is_ignored() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon_at(&mut srv, 14.5);
    srv.tick_n(2);
    post_step_from_player(&mut srv, BlockPos::new(-12, 201, 0));
    srv.tick_n(12);
    assert_eq!(anger(&srv, eid), 0, "a vibration outside the listener radius is not heard");
    assert!(!brain(&srv, eid).has_memory(MemoryModuleType::VibrationCooldown));
}

/// `VIBRATION_COOLDOWN` (40 ticks, `Warden`) holds the listener: a second
/// vibration inside it is refused; once it expires the next one is heard.
#[test]
fn vibration_cooldown_holds_the_listener_for_forty_ticks() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon_at(&mut srv, 14.5);
    srv.tick_n(2);
    post_step_from_player(&mut srv, BlockPos::new(10, 201, 0));
    srv.tick_n(12);
    let first = anger(&srv, eid);
    assert!((30..80).contains(&first), "first vibration heard (got {first})");
    post_step_from_player(&mut srv, BlockPos::new(10, 201, 0));
    srv.tick_n(10);
    assert!(
        anger(&srv, eid) <= first,
        "the cooldown refuses the second vibration (no +35; the 20-tick decay may take 1)"
    );
    srv.tick_n(30);
    post_step_from_player(&mut srv, BlockPos::new(10, 201, 0));
    srv.tick_n(12);
    let third = anger(&srv, eid);
    assert!(third >= first + 25, "the vibration after the cooldown is heard (got {third})");
}

/// The player stands 8 blocks from the warden with no game event: the warden keeps
/// its anger at zero. (The retired proximity stand-in angered it on every tick.)
#[test]
fn proximity_alone_does_not_anger_the_warden() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon_at(&mut srv, 4.5);
    srv.tick_n(60);
    assert_eq!(anger(&srv, eid), 0, "a nearby player without a vibration does not anger the warden");
}

/// `(tickCount + id) % 120 == 0` → `applyDarknessAround(level, pos, this, 20)`:
/// a survival player 19 blocks away is darkened within 125 ticks.
#[test]
fn darkness_pulse_reaches_survival_players_within_twenty_blocks() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let _eid = summon_at(&mut srv, 6.5);
    srv.tick_n(125);
    assert!(!srv.player_mut(N).effects.is_empty(), "the pulse darkens the player within 20 blocks");
}

/// The same pulse does not reach a player 27 blocks away.
#[test]
fn darkness_pulse_stays_out_beyond_twenty_blocks() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let _eid = summon_at(&mut srv, 14.5);
    srv.tick_n(125);
    assert!(srv.player_mut(N).effects.is_empty(), "the pulse stops at 20 blocks");
}

/// An arrow the player owns, lying in the ground at `at`. It is spawned out of the warden's
/// listener range, so its spawn event (`PROJECTILE_SHOOT`) is not heard; the test posts the
/// landing itself.
fn owned_arrow_at(srv: &mut TestServer, owner: i32, at: Vec3) -> i32 {
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Arrow {
            base_damage: 2.0,
            crit: false,
            pickup: 0,
            life: 0,
            in_ground: true,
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
        at,
        Vec3::new(0.0, 0.0, 0.0),
        0.0,
        0.0,
        Some(owner),
    )
}

/// `Projectile`'s landing event with the projectile as the source (`GameEvent.Context.sourceEntity`).
fn post_projectile_land(srv: &mut TestServer, arrow: i32, at: BlockPos) {
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.game_event(GameEvent::PROJECTILE_LAND, center_of(at), GameEventCtx::of_source(Some(arrow)));
}

/// `Warden.VibrationUser.onReceiveVibration` (`Warden`): a projectile source within 30
/// blocks of the warden carries its `Projectile.getOwner` (`VibrationInfo.getProjectileOwner`). Outside
/// RECENT_PROJECTILE the owner is angered by 10 and the memory is armed for 100 ticks
/// a landing inside that window angers the owner by 35.
#[test]
fn projectile_landing_angers_its_owner_by_ten_then_thirty_five_in_the_recent_window() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon_at(&mut srv, 14.5);
    srv.tick_n(2);
    let owner = srv.eid(N);
    let arrow = owned_arrow_at(&mut srv, owner, Vec3::new(-8.5, 201.5, 0.5));
    post_projectile_land(&mut srv, arrow, BlockPos::new(10, 201, 0));
    srv.tick_n(12);
    let first = anger(&srv, eid);
    assert!((8..=10).contains(&first), "the owner is angered by 10 outside the window (got {first})");
    assert!(brain(&srv, eid).has_memory(MemoryModuleType::RecentProjectile), "the landing arms RECENT_PROJECTILE");
    // Past the 40-tick vibration cooldown, still inside the 100-tick RECENT_PROJECTILE window.
    srv.tick_n(40);
    post_projectile_land(&mut srv, arrow, BlockPos::new(10, 201, 0));
    srv.tick_n(12);
    let second = anger(&srv, eid);
    assert!(second >= first + 25, "a landing inside the window angers the owner by 35 (got {second} after {first})");
}
