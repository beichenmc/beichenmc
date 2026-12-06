//! Rain on entities: a burning entity in the rain is put out
//! (`Entity.move`'s `if (isInRain()) clearFire()`, `Entity`, with
//! `isInRain`), and the same entity under a roof keeps
//! burning — the sky gate is what makes shelter work.
//!
//! `Entity.isInRain` is `isRainingAt(feet) || isRainingAt(bbox.maxY)`, so a
//! mob under a roof is dry even in a downpour.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "WxEnt";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    (srv, c)
}

fn fire_ticks(srv: &TestServer, eid: i32) -> i32 {
    srv.server.entity_of(eid).map(|e| e.remaining_fire_ticks).unwrap_or(0)
}

/// A burning zombie under open sky in the rain is extinguished.
#[test]
fn rain_puts_out_a_burning_mob_under_open_sky() {
    let (mut srv, _c) = boot();
    srv.cmd("weather rain 1200");
        srv.cmd("fillbiome -3 200 -3 3 210 3 minecraft:plains");
srv.cmd("fill -3 200 -3 3 200 3 minecraft:stone");
    srv.cmd("fill -3 201 -3 3 312 3 minecraft:air");
    // The zombie this test summons: `summon_eid` returns its eid, so a zombie spawned elsewhere in the level is never read.
    let eid = srv.summon_eid("minecraft:zombie", 1.5, 201.0, 1.5, "{}");
    srv.tick_n(2);
    // The burning state set the way a fire source does it (`igniteForSeconds`).
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.remaining_fire_ticks = 200;
    }
    assert!(fire_ticks(&srv, eid) > 0, "the zombie starts on fire");
    assert!(
        beichen_server::gameplay::mobs::mob_in_rain_for_test(&srv.server, eid),
        "the zombie stands in the rain"
    );
    srv.tick_n(4);
    assert_eq!(
        fire_ticks(&srv, eid),
        0,
        "the rain put the fire out at once (isInRain → clearFire)"
    );
}

/// The same burning zombie under a stone roof keeps burning: no sky access,
/// no rain.
#[test]
fn a_roof_keeps_a_burning_mob_alight() {
    let (mut srv, _c) = boot();
    srv.cmd("weather rain 1200");
    srv.cmd("fill -3 200 -3 3 200 3 minecraft:stone");
    srv.cmd("fill -3 201 -3 3 312 3 minecraft:air");
    // A roof over the mob's cell only.
    srv.cmd("fill 0 205 0 2 205 2 minecraft:stone");
    let eid = srv.summon_eid("minecraft:zombie", 1.5, 201.0, 1.5, "{}");
    srv.tick_n(2);
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.remaining_fire_ticks = 200;
    }
    assert!(!beichen_server::gameplay::mobs::mob_in_rain_for_test(&srv.server, eid), "the roof keeps it dry");
    srv.tick_n(6);
    assert!(
        fire_ticks(&srv, eid) > 0,
        "a roofed mob stays on fire (got {} ticks)",
        fire_ticks(&srv, eid)
    );
}

/// In clear weather a burning mob keeps burning — the extinguish is purely the
/// rain predicate, not a general timer.
#[test]
fn clear_weather_leaves_a_burning_mob_alone() {
    let (mut srv, _c) = boot();
    srv.cmd("weather clear 1200");
    srv.cmd("fill -3 200 -3 3 200 3 minecraft:stone");
    srv.cmd("fill -3 201 -3 3 312 3 minecraft:air");
    let eid = srv.summon_eid("minecraft:zombie", 1.5, 201.0, 1.5, "{}");
    srv.tick_n(2);
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.remaining_fire_ticks = 200;
    }
    srv.tick_n(6);
    assert!(fire_ticks(&srv, eid) > 0, "no rain, no extinguish");
}

/// A burning PLAYER in the rain is put out too (`Entity.move` runs for every
/// entity).
#[test]
fn rain_puts_out_a_burning_player() {
    let (mut srv, mut c) = boot();
    srv.cmd("weather rain 1200");
        srv.cmd("fillbiome -3 200 -3 3 210 3 minecraft:plains");
srv.cmd("fill -3 200 -3 3 200 3 minecraft:stone");
    srv.cmd("fill -3 201 -3 3 312 3 minecraft:air");
    c.sync(&mut srv, 2);
    srv.player_mut(N).fire_ticks = 200;
    let before = srv.player(N).fire_ticks;
    assert!(before > 0, "the player starts burning");
    srv.tick_n(4);
    assert_eq!(
        srv.player(N).fire_ticks,
        0,
        "the rain puts the player's fire out"
    );
}

/// `LivingEntity.aiStep`'s water sensitivity (`LivingEntity`):
/// an enderman in water or rain takes 1 `drown` damage per tick
/// (`Enderman.isSensitiveToWater` → true, `Enderman`). A zombie
/// in the same rain takes nothing — the hook is per-mob.
#[test]
fn rain_hurts_a_sensitive_mob_and_not_a_plain_one() {
    let (mut srv, _c) = boot();
    srv.cmd("weather rain 1200");
    srv.cmd("fillbiome -3 200 -3 3 210 3 minecraft:plains");
    // A solid floor from y 190 to 200 and open air above it across ±20 blocks. The enderman's
    // landing is `y ± 8` around its feet (`Entity.randomTeleport`); without the floor, a landing
    // below the platform falls into the void and the enderman dies there, which is fixture noise.
    // With it, a landing inside the floor is rejected and the enderman stays on the platform.
    srv.cmd("fill -20 190 -20 20 200 20 minecraft:stone");
    srv.cmd("fill -20 201 -20 20 212 20 minecraft:air");
    let out = srv.cmd("summon minecraft:enderman 2 201 2 {}");
    assert!(out.contains("Summoned"), "enderman summon: {out}");
    let out = srv.cmd("summon minecraft:zombie -2 201 -2 {}");
    assert!(out.contains("Summoned"), "zombie summon: {out}");
    let health = |srv: &TestServer, ty: &str| -> f32 {
        srv.server
            .overworld()
            .entities
            .iter()
            .find_map(|e| match &e.data {
                EntData::Mob(m) if m.type_name() == ty => Some(m.living.health),
                _ => None,
            })
            .unwrap_or(-1.0)
    };
    let enderman_before = health(&srv, "minecraft:enderman");
    let zombie_before = health(&srv, "minecraft:zombie");
    assert!(enderman_before > 0.0 && zombie_before > 0.0, "both mobs exist");
    // The first tick is the rain's drown hit: `LivingEntity.aiStep` hurts the enderman
    // by 1, then its water/rain escape teleports it (`Enderman.teleport`, ±32 blocks in y), so later
    // ticks can carry it off the platform. Read the health on that first tick, while it is still here.
    srv.tick();
    let enderman_after = health(&srv, "minecraft:enderman");
    let zombie_after = health(&srv, "minecraft:zombie");
    assert!(
        enderman_after < enderman_before,
        "rain hurts the enderman ({enderman_before} -> {enderman_after})"
    );
    assert_eq!(
        zombie_after, zombie_before,
        "rain does not hurt a zombie ({zombie_before} -> {zombie_after})"
    );
}

/// `FarmlandBlock.randomTick` (`FarmlandBlock`): a dry farmland
/// cell in the rain jumps to moisture 7 (`level.isRainingAt(pos.above())`),
/// while the same cell in clear weather decays a step at a time.
///
/// Driven through `blocks::tick_random` — the real `BlockState.randomTick`
/// dispatch — not through the handler directly, so the test also pins that
/// farmland is actually ROUTED there (`Kind::Soil` used to send every soil
/// block to the grass spread pass, which left `FarmlandBlock.randomTick` dead
/// code no server tick could ever reach).
#[test]
fn rain_saturates_farmland_and_dry_weather_drains_it() {
    let (mut srv, _c) = boot();
    srv.cmd("fill -3 199 -3 3 199 3 minecraft:stone");
    srv.cmd("fill -3 200 -3 3 312 3 minecraft:air");
    // Only the explicit `tick_random` calls below may move the moisture: a
    // world random tick landing on the cell during `tick_n` drains an extra step.
    srv.cmd("gamerule random_tick_speed 0");
    let farm = mc_data::math::BlockPos::new(0, 200, 0);
    // Farmland with moisture 0 and a crop above (so it maintains itself).
    let st = mc_data::block::Block::from_name("minecraft:farmland")
        .expect("farmland")
        .default_state()
        .with_property("moisture", "0")
        .expect("moisture 0");
    srv.server
        .level_mut(beichen_server::level::LevelId::OVERWORLD)
        .world
        .set_block(farm, st);
    srv.cmd("setblock 0 201 0 minecraft:wheat[age=0]");
    srv.cmd("weather rain 3000");
    srv.tick_n(2);
    let lid = srv.server.player_level(srv.eid(N));
    {
        let mut ctx = srv.server.level_ctx(lid);
        beichen_world::blocks::tick_random(&mut ctx, farm, st);
    }
    let wet = srv
        .server
        .level(lid)
        .world
        .block_state(farm)
        .property("moisture")
        .and_then(|m| m.parse::<i32>().ok())
        .unwrap_or(-1);
    assert_eq!(wet, 7, "rain saturates farmland to moisture 7 (got {wet})");

    // Clear weather: it drains one step per random tick.
    srv.cmd("weather clear 3000");
    srv.tick_n(2);
    let st = srv.server.level(lid).world.block_state(farm);
    let mut ctx = srv.server.level_ctx(lid);
    beichen_world::blocks::tick_random(&mut ctx, farm, st);
    let dry = srv
        .server
        .level(lid)
        .world
        .block_state(farm)
        .property("moisture")
        .and_then(|m| m.parse::<i32>().ok())
        .unwrap_or(-1);
    assert_eq!(dry, 6, "clear weather drains one step (got {dry})");
}
