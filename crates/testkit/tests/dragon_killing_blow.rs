//! `LivingEntity.handleKillingBlow` (`LivingEntity`, 26.2) and
//! `EnderDragon`'s override (`EnderDragon`, 26.2): the lethal
//! hit's `die()` runs the `handleKillingBlow` hook (26.2 moved the old
//! in-`hurtServer` dying check there). The dragon override skips `super`, so
//! the dragon never flips `dead`; it stages the second life
//! (`setHealth(1.0F)` + `EnderDragonPhase.DYING`) only while not sitting.
//! `die()` then broadcasts entity event 3 — the death flash
//! (`LivingEntity`, 26.2) — sitting or not.

use beichen_player::entity::store::EntData;
use mc_world::heightmap::HeightmapKind;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::dragon;
use beichen_server::gameplay::mobs::dragon::phases::Phase;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;

const NAME: &str = "DrgKill";

fn dragon_state(srv: &TestServer, eid: i32) -> (f32, u8, bool) {
    srv.server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Dragon(d) => Some((d.health, d.phase, d.dead)),
            _ => None,
        })
        .expect("dragon alive")
}

/// Entity event 3 (`mc_data::entity_event::DEATH`) broadcasts for `eid`.
fn death_flashes(client: &FakeClient, eid: i32) -> usize {
    client
        .all::<wp::EntityEvent>()
        .iter()
        .filter(|e| e.entity_id == eid && e.event_id == 3)
        .count()
}

/// Boot with a player standing under the spawn point `(0, 128, 0)`, so the
/// dragon is in the tracker's `seen_by` and the wire asserts see its events.
fn boot_with_dragon() -> (TestServer, FakeClient, i32, i32) {
    let mut srv = TestServer::new().expect("boot");
    let mut client = FakeClient::connect(&mut srv, NAME);
    client.sync(&mut srv, 4);
    let player = srv.eid(NAME);
    srv.server.teleport_player(player, LevelId::OVERWORLD, Vec3::new(0.5, 100.0, 0.5), 0.0, 0.0);
    client.sync(&mut srv, 2);
    let eid = dragon::spawn_dragon(&mut srv.server, LevelId::OVERWORLD, false, 0.0).expect("spawn");
    // The death flash is an `EntityEvent` broadcast to the dragon's trackers only: hurt it before this client tracks it
    // and no flash is ever sent. The spawn's add-entity lands on the client's own schedule (chunk io is wall-clock), so
    // wait for it rather than assume two ticks cover it.
    client.until(&mut srv, "dragon tracked", 2000, move |c| c.entities.contains_key(&eid));
    client.sync(&mut srv, 2);
    (srv, client, player, eid)
}

/// Not sitting: `handleKillingBlow` stages the second life and `die()`'s
/// death flash follows it.
#[test]
fn lethal_hit_stages_the_second_life_without_the_dead_flag() {
    let (mut srv, mut client, player, eid) = boot_with_dragon();
    let src = mk_simple_source("minecraft:player_attack");
    dragon::hurt_dragon(&mut srv.server, eid, Some(0), &src, 1000.0, Some(player));
    let (health, phase, dead) = dragon_state(&srv, eid);
    assert_eq!(health, 1.0, "second life: setHealth(1.0F) (EnderDragon)");
    assert_eq!(Phase::from_id(phase), Phase::Dying, "setPhase(DYING) (EnderDragon)");
    assert!(!dead, "the EnderDragon.handleKillingBlow override skips super: no dead flip");
    client.until(&mut srv, "dragon death flash", 20, |c| death_flashes(c, eid) >= 1);
    assert_eq!(death_flashes(&client, eid), 1, "die() broadcasts entity event 3 (LivingEntity)");
}

/// Sitting: `handleKillingBlow` does nothing — no second life, no `dead` —
/// and `die()` still flashes; the sitting accumulation then trips TAKEOFF
/// (`EnderDragon`, 26.2).
#[test]
fn lethal_hit_while_sitting_skips_the_second_life() {
    let (mut srv, mut client, player, eid) = boot_with_dragon();
    if let Some(e) = srv.server.level_mut(LevelId::OVERWORLD).entities.get_mut(eid) {
        if let EntData::Dragon(d) = &mut e.data {
            d.phase = Phase::SittingScanning.id();
        }
    }
    let src = mk_simple_source("minecraft:player_attack");
    dragon::hurt_dragon(&mut srv.server, eid, Some(0), &src, 1000.0, Some(player));
    let (health, phase, dead) = dragon_state(&srv, eid);
    assert_eq!(health, 0.0, "no setHealth(1.0F) while sitting (EnderDragon)");
    assert!(!dead, "the EnderDragon.handleKillingBlow override skips super: no dead flip");
    assert_eq!(Phase::from_id(phase), Phase::Takeoff, "the >25% sitting accumulation takes off (EnderDragon)");
    client.until(&mut srv, "dragon death flash", 20, |c| death_flashes(c, eid) >= 1);
    assert_eq!(death_flashes(&client, eid), 1, "die() broadcasts entity event 3 while sitting too (LivingEntity)");
}

/// The full `/damage` lethal path (`DamageCommand` → `EnderDragon.hurt`
/// with no part): the quartered 1000 still kills, `DragonDeathPhase`
/// zeroes the second life inside 10 blocks of the egg target
/// (`DragonDeathPhase`), and `EnderDragon.tickDeath`'s 200-tick
/// animation removes the dragon. Pins the mechanism the lockstep
/// `smp_boss_dragon_respawn` t650 check exercises: before this, the
/// fight-kill test zeroed health directly and never ran DYING.
#[test]
fn lethal_hit_at_the_egg_finishes_the_death_animation() {
    let (mut srv, mut client, player, eid) = boot_with_dragon();
    // Latch the dragon's feet on the death-phase target
    // (`Heightmap.Types.MOTION_BLOCKING` at the fight origin), so the
    // distance gate is deterministic instead of flight-dependent.
    let egg = dragon::egg_height(
        &srv.server,
        LevelId::OVERWORLD,
        HeightmapKind::MotionBlocking,
    )
    .expect("origin chunk resident");
    if let Some(e) = srv.server.level_mut(LevelId::OVERWORLD).entities.get_mut(eid) {
        // Store `pos` is the box center: feet + half the 8-tall box.
        e.pos = Vec3::new(egg.x as f64 + 0.5, egg.y as f64 + 4.0, egg.z as f64 + 0.5);
        e.vel = Vec3::ZERO;
    }
    let src = mk_simple_source("minecraft:generic");
    dragon::hurt_dragon(&mut srv.server, eid, None, &src, 1000.0, Some(player));
    let (health, phase, _) = dragon_state(&srv, eid);
    assert_eq!(health, 1.0, "second life staged (EnderDragon.handleKillingBlow)");
    assert_eq!(Phase::from_id(phase), Phase::Dying);
    client.until_server(&mut srv, "dying dragon removed", 400, |s| {
        s.level(LevelId::OVERWORLD).entities.get(eid).is_none()
    });
    assert!(
        srv.server.level(LevelId::OVERWORLD).entities.get(eid).is_none(),
        "tickDeath removed the dragon after its 200-tick animation"
    );
}
