//! M4 nether mobs in-process.
//! - A blaze charges (`DATA_FLAGS_ID` bit 0), then shoots small fireballs at
//!   a player in range (`Blaze.BlazeAttackGoal`, `Blaze`); a
//!   hit ignites the player and deals `fireball` damage
//!   (`SmallFireball.onHitEntity`, `SmallFireball`).
//! - The blaze is fire-immune (`EntityType.BLAZE.fireImmune()`,
//!   `Entity.isInvulnerableToBase`) and takes drown damage in water
//!   (`isSensitiveToWater`).
//! - A small fireball striking a block lights fire in front of the face
//!   unless a mob shot it with `mob_griefing` off
//!   (`SmallFireball.onHitBlock`, `SmallFireball`).

use beichen_player::entity::store::EntData;
use beichen_player::entity::living::MobVariant;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "NetherT";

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

fn blaze_charged(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).is_some_and(|e| {
        matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Blaze { charged: true, .. }))
    })
}

fn health(srv: &TestServer, eid: i32) -> f32 {
    srv.server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.living.health),
            _ => None,
        })
        .unwrap_or(0.0)
}

fn small_fireballs(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::SmallFireball { .. }))
        .count()
}

#[test]
fn blaze_charges_then_shoots_small_fireballs_that_burn_the_player() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    // 8 blocks out, same height: inside the 48-block follow range, outside
    // the 2-block melee radius.
    let blaze = summon(&mut srv, "blaze", 8.5, 201.0, 0.5);
    srv.tick_until("blaze charges", 200, |s| {
        s.entity_of(blaze).is_some_and(|e| {
            matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Blaze { charged: true, .. }))
        })
    });
    assert!(blaze_charged(&srv, blaze));
    // The 60-tick charge, then the first shot.
    srv.tick_until("blaze fires a small fireball", 120, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| !e.removed && matches!(e.data, EntData::SmallFireball { .. }))
    });
    let start = srv.health(N);
    // A volley is 3 shots 6 ticks apart; at least one reaches the player
    // (the triangle spread is small at 8 blocks). The blaze hovers above the
    // player, and the fireball's flight time from its climb height is ~200
    // ticks (measured 106..266 from the summon across 15 runs), so the budget
    // covers the observed worst case instead of truncating at the median.
    srv.tick_until("a small fireball hits the player", 400, |s| {
        s.players.players.values().any(|p| p.identity.name == N && (p.fire_ticks > 0 || p.health < start))
    });
    c.sync(&mut srv, 2);
    assert!(srv.player(N).fire_ticks > 0 || srv.health(N) < start, "fireball must ignite or hurt the player");
    // After the volley the blaze rests uncharged (`attackStep > 4` →
    // `setCharged(false)`).
    srv.tick_until("blaze rests after the volley", 200, |s| {
        !s.entity_of(blaze).is_some_and(|e| {
            matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Blaze { charged: true, .. }))
        })
    });
}

#[test]
fn blaze_is_fire_immune_but_drowns_in_water() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let blaze = summon(&mut srv, "blaze", 5.5, 201.0, 5.5);
    if let Some(e) = srv.server.entity_of_mut(blaze) {
        if let EntData::Mob(m) = &mut e.data {
            m.no_ai = true;
        }
    }
    let full = health(&srv, blaze);
    // Standing in lava: `#is_fire` damage is refused outright.
    srv.cmd("setblock 5 201 5 minecraft:lava");
    srv.tick_n(40);
    assert_eq!(health(&srv, blaze), full, "a fire-immune blaze takes no lava/fire damage");
    // In water: 1.0 drown damage per tick through `isSensitiveToWater`.
    srv.cmd("setblock 5 201 5 minecraft:water");
    srv.tick_n(20);
    assert!(health(&srv, blaze) < full, "a blaze in water takes drown damage");
}

#[test]
fn small_fireball_lights_the_struck_face_only_with_mob_griefing() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // A stone block at x=6 on the platform; fireballs fly +x from
    // (2.5, 201.5, 2.5). The fire cell (5, 201, 2) sits on the sturdy
    // platform, so `FireBlock.canSurvive` keeps it.
    srv.cmd("setblock 6 201 2 minecraft:stone");
    let spawn = |srv: &mut TestServer, owner: Option<i32>| {
        beichen_server::gameplay::entities::spawn_entity(
            &mut srv.server,
            beichen_server::level::LevelId::OVERWORLD,
            EntData::SmallFireball { owner, life: 0 },
            Vec3::new(2.5, 201.5, 2.5),
            Vec3::new(0.1, 0.0, 0.0),
            0.0,
            0.0,
            owner,
        )
    };
    let fire_at = |srv: &TestServer| {
        srv.server.overworld().world.block_state(BlockPos::new(5, 201, 2)).block().name() == "minecraft:fire"
    };
    // A mob-owned shot with mob_griefing off places nothing.
    let blaze = summon(&mut srv, "blaze", 2.5, 205.0, 8.5);
    if let Some(e) = srv.server.entity_of_mut(blaze) {
        if let EntData::Mob(m) = &mut e.data {
            m.no_ai = true;
        }
    }
    srv.cmd("gamerule mob_griefing false");
    spawn(&mut srv, Some(blaze));
    srv.tick_until("fireball spent on the wall", 200, |s| {
        !s.overworld().entities.iter().any(|e| !e.removed && matches!(e.data, EntData::SmallFireball { .. }))
    });
    assert!(!fire_at(&srv), "mob_griefing false: a mob's fireball must not place fire");
    assert_eq!(small_fireballs(&srv), 0, "the fireball is discarded on hit");
    // With mob_griefing on, the cell in front of the west face catches fire.
    srv.cmd("gamerule mob_griefing true");
    spawn(&mut srv, Some(blaze));
    srv.tick_until("fire placed in front of the wall", 200, |s| {
        s.overworld().world.block_state(BlockPos::new(5, 201, 2)).block().name() == "minecraft:fire"
    });
}
