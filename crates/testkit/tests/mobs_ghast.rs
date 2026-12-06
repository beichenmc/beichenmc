//! Ghast in-process (`Ghast`, 26.2).
//! - A ghast with a target charges (`DATA_IS_CHARGING`, metadata 16) and
//!   shoots a `LargeFireball` (`GhastShootFireballGoal`); the
//!   shot hurts the player (`LargeFireball.onHitEntity` + explosion,
//!   ).
//! - A ghast does not fall under gravity (`Ghast.travel` → `travelFlying`,
//!   ).
//! - A player melee hit deflects the large fireball (AIM_DEFLECT +
//!   re-own, `Player.deflectProjectile` `Player`) and the
//!   reflected shot kills the ghast (`Ghast.hurtServer` 1000,
//!   `Ghast`).
//! - The explosion destroys blocks only with `mob_griefing` on
//!   (`ServerLevel.explode` MOB branch).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "GhastT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    srv.summon(kind, x, y, z, "")
}

fn ghast_charging(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).is_some_and(|e| {
        matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Ghast { charging: true, .. }))
    })
}

fn ghast_health(srv: &TestServer, eid: i32) -> f32 {
    srv.server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.living.health),
            _ => None,
        })
        .unwrap_or(0.0)
}

fn large_fireballs(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::LargeFireball { .. }))
        .count()
}

fn set_no_ai(srv: &mut TestServer, eid: i32) {
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            m.no_ai = true;
        }
    }
}

#[test]
fn ghast_charges_then_shoots_a_large_fireball_that_hits_the_player() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // 8 blocks out, same height: inside the 64-block shot range, outside
    // the 4-block |dy| filter's relevance (dy = 0).
    let ghast = summon(&mut srv, "ghast", 8.5, 201.0, 0.5);
    srv.tick_until("ghast charges", 400, |s| {
        s.entity_of(ghast).is_some_and(|e| {
            matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Ghast { charging: true, .. }))
        })
    });
    assert!(ghast_charging(&srv, ghast));
    // At chargeTime 20 the fireball spawns (`Ghast`).
    srv.tick_until("ghast fires a large fireball", 200, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| !e.removed && matches!(e.data, EntData::LargeFireball { .. }))
    });
    assert!(large_fireballs(&srv) >= 1, "a large fireball must be spawned");
    // It flies at the player (the ghast faces its target), so the player
    // takes the 6-damage hit / explosion.
    let start = srv.health(N);
    srv.tick_until("the large fireball reaches the player", 300, |s| {
        s.players.players.values().any(|p| p.identity.name == N && (p.fire_ticks > 0 || p.health < start))
    });
    c.sync(&mut srv, 2);
    assert!(
        srv.player(N).fire_ticks > 0 || srv.health(N) < start,
        "the ghast's large fireball must hurt or ignite the player"
    );
}

#[test]
fn ghast_does_not_fall_under_gravity() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let ghast = summon(&mut srv, "ghast", 5.5, 215.0, 5.5);
    set_no_ai(&mut srv, ghast);
    let y0 = srv.server.entity_of(ghast).map(|e| e.pos.y).unwrap();
    srv.tick_n(100);
    let y1 = srv
        .server
        .entity_of(ghast)
        .map(|e| e.pos.y)
        .expect("ghast still alive");
    assert!(
        (y1 - y0).abs() < 1.0e-6,
        "a ghast must float (y {y0} -> {y1}); travelFlying has no gravity"
    );
}

#[test]
fn player_melee_deflects_the_fireball_and_kills_the_ghast() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // The ghast hovers 9 blocks away on -x; no AI so it stays put.
    let ghast = summon(&mut srv, "ghast", -8.5, 201.0, 0.5);
    set_no_ai(&mut srv, ghast);
    // Face -x: yaw 90 → look angle (-1, 0, 0).
    {
        let p = srv.player_mut(N);
        p.y_rot = 90.0;
        p.x_rot = 0.0;
    }
    // A large fireball 2.5 blocks towards the ghast, at rest, owned by the
    // ghast (`new LargeFireball(level, ghast, dir, power)`,
    // `Ghast`) — so the AIM_DEFLECT along the player's look
    // sends it away from the player into the ghast.
    let fb = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        EntData::LargeFireball { owner: Some(ghast), explosion_power: 1, biden_blast: None },
        Vec3::new(-2.5, 201.5, 0.5),
        Vec3::default(),
        0.0,
        0.0,
        Some(ghast),
    );
    srv.tick_n(2);
    assert_eq!(large_fireballs(&srv), 1, "the fireball survives at rest");
    let pid = srv.player(N).eid;
    // Melee: `Player.attack` → `deflectProjectile` (`Player`).
    // Send the attack and read the owner tick by tick: the reflected fireball
    // flies about a block a tick and is consumed on the ghast a few ticks later,
    // so a round trip (`attack`) can end after it is gone under load.
    c.send(sb::Attack::ID, &sb::Attack { entity_id: fb });
    c.send(sb::Punch::ID, &sb::Punch);
    // AIM_DEFLECT (`ProjectileDeflection`): velocity = the
    // attacker's look angle, owner = the attacker.
    srv.tick_until("the fireball is re-owned by the player", 400, |s| {
        s.entity_of(fb).map(|e| e.owner == Some(pid)).unwrap_or(false)
    });
    let vel = srv.server.entity_of(fb).map(|e| e.vel).expect("fireball in flight");
    assert!(
        vel.x < -0.9 && vel.y.abs() < 1.0e-3 && vel.z.abs() < 1.0e-3,
        "deflected along the player's look (-1, 0, 0): {vel:?}"
    );
    // The reflected shot flies into the ghast and `Ghast.hurtServer`
    // (`Ghast`) turns it into 1000 damage.
    srv.tick_until("the reflected fireball kills the ghast", 200, |s| {
        s.entity_of(ghast).map(|e| e.removed).unwrap_or(true)
    });
    let health = ghast_health(&srv, ghast);
    assert!(health <= 0.0, "the reflected fireball kills the ghast (health {health})");
}

#[test]
fn large_fireball_explosion_destroys_blocks_only_with_mob_griefing() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // A netherrack wall at x=6 (resistance 0.4 — a radius-1 blast is
    // stopped by stone's 6 per `ServerExplosion`'s ray cost); fireballs
    // fly +x from (2.5, 201.5, 2.5).
    srv.cmd("setblock 6 201 2 minecraft:netherrack");
    srv.cmd("setblock 6 202 2 minecraft:netherrack");
    let ghast = summon(&mut srv, "ghast", 2.5, 210.0, 8.5);
    set_no_ai(&mut srv, ghast);
    let spawn = |srv: &mut TestServer| {
        beichen_server::gameplay::entities::spawn_entity(
            &mut srv.server,
            beichen_server::level::LevelId::OVERWORLD,
            EntData::LargeFireball { owner: Some(ghast), explosion_power: 1, biden_blast: None },
            Vec3::new(2.5, 201.5, 2.5),
            Vec3::new(0.1, 0.0, 0.0),
            0.0,
            0.0,
            Some(ghast),
        )
    };
    let wall_intact = |srv: &TestServer| {
        srv.server.overworld().world.block_state(BlockPos::new(6, 201, 2)).block().name()
            == "minecraft:netherrack"
    };
    // `mob_griefing` off → `BlockInteraction::Keep` (`ServerLevel`).
    srv.cmd("gamerule mob_griefing false");
    spawn(&mut srv);
    srv.tick_until("fireball spent on the wall", 200, |s| {
        !s.overworld().entities.iter().any(|e| !e.removed && matches!(e.data, EntData::LargeFireball { .. }))
    });
    assert!(wall_intact(&srv), "mob_griefing false: the blast must not destroy blocks");
    // On → `Destroy` (the drop-decay rule decides loot, not destruction).
    srv.cmd("gamerule mob_griefing true");
    spawn(&mut srv);
    srv.tick_until("blast destroys the wall", 200, |s| {
        s.overworld().world.block_state(BlockPos::new(6, 201, 2)).block().name() != "minecraft:netherrack"
    });
    assert!(!wall_intact(&srv), "mob_griefing true: the blast destroys blocks");
}

/// `nether/return_to_sender` (`VanillaNetherAdvancements`) is a
/// `KilledTrigger` whose criterion is
/// `player_killed_entity` + `entity = minecraft:ghast` +
/// `killing_blow.damage_type` in `#is_projectile` + `killing_blow.direct_entity
/// = minecraft:fireball`. The `direct_entity` half is the whole point: the
/// reflected shot's direct entity is the FIREBALL (whose owner became the
/// player via `Projectile.deflect`, `Projectile`), not the player.
///
/// This drives the real reflect path (melee `AIM_DEFLECT`) and asserts the
/// advancement lands. Before the fix both advancement call sites passed the
/// killer as `direct_entity`, so this advancement could never be earned.
#[test]
fn a_reflected_fireball_kill_awards_return_to_sender() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // The ghast and the fireball are spawned in the overworld, so the player must
    // be there too: vanilla resolves the attack target in the attacker's own
    // level only (`ServerGamePacketListenerImpl`). The criterion has
    // no dimension condition.
    srv.tp(N, 0.5, 70.0, 0.5);
    c.sync(&mut srv, 4);
    let ghast = summon(&mut srv, "ghast", -8.5, 70.0, 0.5);
    set_no_ai(&mut srv, ghast);
    {
        let p = srv.player_mut(N);
        p.y_rot = 90.0;
        p.x_rot = 0.0;
    }
    let pid = srv.player(N).eid;
    // `new LargeFireball(level, ghast, dir, power)` — the ghast owns it until
    // the player deflects it.
    let fb = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        EntData::LargeFireball { owner: Some(ghast), explosion_power: 1, biden_blast: None },
        Vec3::new(-2.5, 70.5, 0.5),
        Vec3::default(),
        0.0,
        0.0,
        Some(ghast),
    );
    srv.tick_n(2);
    c.send(sb::Attack::ID, &sb::Attack { entity_id: fb });
    c.send(sb::Punch::ID, &sb::Punch);
    srv.tick_until("the fireball is re-owned by the player", 400, |s| {
        s.entity_of(fb).map(|e| e.owner == Some(pid)).unwrap_or(false)
    });
    srv.tick_until("the reflected fireball kills the ghast", 200, |s| {
        s.entity_of(ghast).map(|e| e.removed).unwrap_or(true)
    });

    let id = "minecraft:nether/return_to_sender";
    let earned = beichen_server::gameplay::advancements::state_of(&srv.server, pid)
        .and_then(|s| s.progress(id))
        .is_some_and(|p| p.is_criterion_done("killed_ghast"));
    assert!(
        earned,
        "{id}'s `killed_ghast` criterion must fire for a reflected-fireball \
         kill: killing_blow.direct_entity is the FIREBALL \
         (VanillaNetherAdvancements)"
    );
}

/// `GhastShootFireballGoal` aims with the ghast's head (`Ghast`, `getViewVector` reads `yHeadRot`
/// through `LivingEntity.getViewYRot`, `LivingEntity`), not its body yaw. The ghast spawns facing +z
/// (body yaw 0) while the player is at -x, so its head turns west; the fireball must spawn on the west side.
#[test]
fn a_ghast_fires_along_its_head_yaw_not_its_body_yaw() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let ghast = summon(&mut srv, "ghast", 8.5, 201.0, 0.5);
    // Pin the body yaw to +z before each tick: look control turns the head to the player at -x, so the head and body
    // differ. The first large fireball that appears is the shot.
    let mut fired = false;
    for _ in 0..600 {
        if let Some(e) = srv.server.entity_of_mut(ghast) {
            e.y_rot = 0.0;
            if let EntData::Mob(m) = &mut e.data {
                m.ai.state.y_rot = 0.0;
                m.ai.state.y_body_rot = 0.0;
            }
        }
        srv.tick_n(1);
        if large_fireballs(&srv) >= 1 {
            fired = true;
            break;
        }
    }
    assert!(fired, "the ghast fires a large fireball");
    let fireball = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::LargeFireball { .. }))
        .expect("a large fireball");
    let (vx, vz) = (fireball.vel.x, fireball.vel.z);
    // `GhastShootFireballGoal` aims from `ghast + view * 4` at the player (`Ghast`): with the view on the head,
    // the velocity points straight at the player. The body view (+z) would offset it 4 blocks, about 27 degrees off.
    let g = srv.server.entity_of(ghast).expect("ghast").pos;
    let (tx, tz) = (0.5 - g.x, 0.5 - g.z);
    let cos = (vx * tx + vz * tz) / ((vx * vx + vz * vz).sqrt() * (tx * tx + tz * tz).sqrt());
    assert!(
        cos > 0.99,
        "the shot must aim along the head at the player: velocity {:?}, ghast {g:?}, cos {cos}",
        fireball.vel
    );
}
