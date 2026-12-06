//! Round-6 mob combat and targeting fixes (R6-22, 37, 64, 65, 66, 97): every test pins one vanilla behaviour.
//!
//! - R6-22 `EnderDragon.canAttack` = `canBeSeenAsEnemy` (`EnderDragon`): the dragon's target
//!   selectors skip creative, dead, spectator and hidden players.
//! - R6-37 `Entity.checkBelowWorld` (`Entity`) runs for a shulker bullet: it is discarded below the world.
//! - R6-64 `Warden.canTargetEntity` (`Warden`): a hidden player never becomes an anger suspect.
//! - R6-65 `AngerManagement.tick` (`AngerManagement`): a killed suspect is dropped, a suspect that left
//!   through a dimension change or a chunk unload is parked by uuid.
//! - R6-66 `Shulker.hitByShulkerBullet` (`Shulker`): the copy lands at the parent's old position, and
//!   the neighbour count is a cube over the alive shulkers.
//! - R6-97 `EvokerFangs.dealDamageTo` (`EvokerFangs`): the owner's allies are spared.

use std::path::{Path, PathBuf};

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::{dragon, shulker, warden};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "R6Mob";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.server.core.config.difficulty = "normal".to_string();
    c.sync(&mut srv, 4);
    (srv, c)
}

// ---------------------------------------------------------------------------
// R6-22: dragon target selection
// ---------------------------------------------------------------------------

/// Creative, dead, spectator and hidden players are nearer to the anchor than a live survival player, and none of
/// them is a target: `TargetingConditions.test` calls `targeter.canAttack(target)` first, which for the
/// dragon is `canBeSeenAsEnemy` (`EnderDragon`).
#[test]
fn the_dragon_only_targets_players_it_can_see_as_enemies() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let names = ["DrgCreative", "DrgDead", "DrgSpectator", "DrgHidden", "DrgLive"];
    let mut clients: Vec<FakeClient> = names.iter().map(|n| FakeClient::connect(&mut srv, n)).collect();
    for (i, n) in names.iter().enumerate() {
        // The live player is the farthest from the anchor `(0, 201, 0)`.
        let d = if *n == "DrgLive" { 12.5 } else { 1.5 + i as f64 };
        srv.tp(n, d, 201.0, 0.5);
        srv.player_mut(n).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    }
    srv.player_mut("DrgCreative").gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.player_mut("DrgDead").dead = true;
    srv.player_mut("DrgSpectator").gamemode = beichen_player::GAMEMODE_SPECTATOR;
    srv.player_mut("DrgHidden").hidden_by_default = true;
    for c in &mut clients {
        c.sync(&mut srv, 1);
    }
    let live = srv.eid("DrgLive");
    let anchor = Vec3::new(0.0, 201.0, 0.0);
    assert_eq!(
        dragon::nearest_player(&srv.server, LevelId::OVERWORLD, anchor, None, None, false),
        Some(live),
        "only the survival player in view is a dragon target (EnderDragon)"
    );

    // The same selector with no live player left finds nobody (the holding pattern keeps circling).
    srv.player_mut("DrgLive").gamemode = beichen_player::GAMEMODE_CREATIVE;
    assert_eq!(dragon::nearest_player(&srv.server, LevelId::OVERWORLD, anchor, None, None, false), None);
}

// ---------------------------------------------------------------------------
// R6-37: shulker bullet below the world
// ---------------------------------------------------------------------------

/// `Entity.baseTick` → `checkBelowWorld` (`Entity`, `onBelowWorld` discards): a bullet that lost its
/// target over the void is removed once its feet are below `minY - 64`, instead of falling (and scanning every
/// entity of the level each tick) forever.
#[test]
fn a_shulker_bullet_below_the_world_is_discarded() {
    let (mut srv, _c) = boot();
    let min_y = srv.server.level(LevelId::OVERWORLD).spec.min_y;
    let spawn = |srv: &mut TestServer, y: f64| {
        beichen_server::gameplay::entities::spawn_entity(
            &mut srv.server,
            LevelId::OVERWORLD,
            EntData::ShulkerBullet { owner: None, target: None, move_dir: 0xff, flight_steps: 0, td_x: 0.0, td_y: 0.0, td_z: 0.0 },
            Vec3::new(0.5, y, 0.5),
            Vec3::ZERO,
            0.0,
            0.0,
            None,
        )
    };
    // A bullet inside the world falls but stays.
    let above = spawn(&mut srv, f64::from(min_y) - 40.0);
    shulker::tick_bullet(&mut srv.server, above);
    assert!(srv.server.entity_of(above).is_some_and(|e| !e.removed), "above minY - 64 the bullet keeps flying");

    // Below `minY - 64` (feet, not centre) it is discarded on its next tick: a centre just above the line with the
    // feet (centre - 0.15625) below it is gone, one whose feet are still above is kept.
    let line = f64::from(min_y) - 64.0;
    let below = spawn(&mut srv, line - 6.0);
    shulker::tick_bullet(&mut srv.server, below);
    assert!(srv.server.entity_of(below).is_none_or(|e| e.removed), "below minY - 64 the bullet is discarded");
    let feet_below = spawn(&mut srv, line + 0.1);
    shulker::tick_bullet(&mut srv.server, feet_below);
    assert!(
        srv.server.entity_of(feet_below).is_none_or(|e| e.removed),
        "the check is on the feet (getY), not the centre: centre {} feet {}",
        line + 0.1,
        line + 0.1 - 0.15625
    );
    let feet_above = spawn(&mut srv, line + 0.2);
    shulker::tick_bullet(&mut srv.server, feet_above);
    assert!(srv.server.entity_of(feet_above).is_some_and(|e| !e.removed), "feet above the line: the bullet stays");
}

// ---------------------------------------------------------------------------
// R6-64 / R6-65: warden anger
// ---------------------------------------------------------------------------

fn summon_warden(srv: &mut TestServer, c: &mut FakeClient) -> i32 {
    let warden = srv.summon_eid("minecraft:warden", 10.5, 201.0, 0.5, "{NoAI:0b}");
    // `/summon` with NBT skips `finalizeSpawn`; arm the warden like a natural spawn so it does not start digging.
    warden::finalize_spawn(&mut srv.server, warden, false);
    c.sync(srv, 2);
    warden
}

fn anger_table(srv: &TestServer, warden: i32) -> beichen_player::anger_management::AngerManagement {
    match &srv.server.entity_of(warden).expect("warden").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Warden { anger, .. } => anger.clone(),
            _ => panic!("not a warden"),
        },
        _ => panic!("not a mob"),
    }
}

/// Ticks until `done` holds for the warden's anger table (a sweep runs every 20 ticks), panicking after `limit`.
fn tick_until_anger(
    srv: &mut TestServer,
    warden: i32,
    limit: usize,
    what: &str,
    done: impl Fn(&beichen_player::anger_management::AngerManagement) -> bool,
) {
    for _ in 0..limit {
        srv.tick();
        if done(&anger_table(srv, warden)) {
            return;
        }
    }
    panic!("{what}: {:?}", anger_table(srv, warden));
}

/// A hidden (vanished) player is no anger suspect: the hurt path (`Warden.hurtServer` → `increaseAngerAt`) and the
/// projectile-owner path both gate on `canTargetEntity`, so neither roars at nor sonic-booms a vanished player.
#[test]
fn a_hidden_player_cannot_anger_the_warden() {
    let (mut srv, mut c) = boot();
    let warden = summon_warden(&mut srv, &mut c);
    let player = srv.eid(N);
    assert!(warden::can_target_entity(&srv.server, warden, Some(player)), "a visible survival player is a target");

    srv.player_mut(N).hidden_by_default = true;
    assert!(!warden::can_target_entity(&srv.server, warden, Some(player)), "a hidden player is no target");
    warden::increase_anger_at(&mut srv.server, warden, Some(player), 100, false);
    warden::increase_anger_at(&mut srv.server, warden, Some(player), 35, true);
    let table = anger_table(&srv, warden);
    assert!(table.suspects.is_empty(), "no anger for a hidden player: {table:?}");
    assert_eq!(warden::active_anger(&srv.server, warden), 0);

    // Control: the same hit once the player is visible again.
    srv.player_mut(N).hidden_by_default = false;
    warden::increase_anger_at(&mut srv.server, warden, Some(player), 100, false);
    assert_eq!(anger_table(&srv, warden).suspects.len(), 1, "a visible player becomes a suspect");
}

/// `AngerManagement.tick` (`AngerManagement`): a suspect that is killed or discarded is dropped; only the
/// `CHANGED_DIMENSION` / `UNLOADED_*` removals park its anger by uuid.
#[test]
fn a_discarded_suspect_is_dropped_not_parked() {
    let (mut srv, mut c) = boot();
    let warden = summon_warden(&mut srv, &mut c);
    let zombie = srv.summon_eid("minecraft:zombie", 6.5, 201.0, 6.5, "{NoAI:1b,PersistenceRequired:1b}");
    // Agitated, not ANGRY: an attack target that turns invalid clears its anger directly (`Warden.onTargetInvalid`).
    warden::increase_anger_at(&mut srv.server, warden, Some(zombie), 60, false);
    assert_eq!(anger_table(&srv, warden).suspects.len(), 1, "the zombie is an anger suspect");

    // One sweep while it lives: it decays, nothing is parked.
    for _ in 0..20 {
        srv.tick();
    }
    let table = anger_table(&srv, warden);
    assert!(table.by_uuid.is_empty(), "a live suspect is not parked: {table:?}");

    srv.server.remove_entity(zombie);
    tick_until_anger(&mut srv, warden, 40, "the discarded suspect leaves the table", |t| t.suspects.is_empty());
    let table = anger_table(&srv, warden);
    assert!(table.by_uuid.is_empty(), "KILLED / DISCARDED removals are dropped, not parked: {table:?}");
}

/// `UNLOADED_TO_CHUNK` (`AngerManagement`): a mob suspect whose chunk unloads is parked by uuid, so its
/// anger returns when the chunk loads again. The sweep sees it while loaded, then the chunk leaves.
#[test]
fn a_suspect_in_an_unloaded_chunk_is_parked() {
    let (mut srv, mut c) = boot();
    let warden = summon_warden(&mut srv, &mut c);
    // A chunk far from every player: loaded once, then left to unload after its 200-tick grace.
    let far = BlockPos::new(3000, 201, 3000);
    srv.ensure_chunks(far, 1);
    let zombie = srv.summon_eid("minecraft:zombie", 3000.5, 201.0, 3000.5, "{NoAI:1b,PersistenceRequired:1b}");
    let uuid = srv.server.entity_of(zombie).expect("zombie").uuid;
    // Agitated (below ANGRY, 80), so the warden's brain does not take the zombie as its attack target: an attack
    // target that turns invalid clears its anger at once (`Warden.onTargetInvalid`), which would hide the sweep.
    warden::increase_anger_at(&mut srv.server, warden, Some(zombie), 60, false);
    assert!(anger_table(&srv, warden).suspects.iter().any(|s| s.uuid == uuid), "the zombie became a suspect");
    srv.server.overworld_mut().world.set_spawn_hold(Vec::new());

    tick_until_anger(&mut srv, warden, 900, "the unloaded suspect is parked by uuid", |t| {
        t.by_uuid.iter().any(|(u, _)| *u == uuid)
    });
    let table = anger_table(&srv, warden);
    assert!(table.suspects.iter().all(|s| s.uuid != uuid), "the suspect left the live list: {table:?}");
}

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles")
}

/// `ServerPlayer.teleport` removes the old player with `CHANGED_DIMENSION` and then `unsetRemoved()`
/// (`ServerPlayer`), so at the next `AngerManagement.tick` the player has no removal reason, fails
/// `canTargetEntity` (`level() != entity.level()`) and is dropped: the park switch
/// (`AngerManagement`) never runs for a player that changed dimension.
#[test]
fn a_suspect_player_that_changes_dimension_is_dropped() {
    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures_dir()).expect("boot cross-level server");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    let warden = summon_warden(&mut srv, &mut c);
    let player = srv.eid(N);
    // Agitated, not ANGRY: an attack target that turns invalid clears its anger directly (`Warden.onTargetInvalid`).
    warden::increase_anger_at(&mut srv.server, warden, Some(player), 60, false);
    assert_eq!(anger_table(&srv, warden).suspects.len(), 1);

    srv.server.teleport_player(player, LevelId(1), Vec3::new(0.5, 201.0, 0.5), 0.0, 0.0);
    tick_until_anger(&mut srv, warden, 120, "the dimension-changed player leaves the table", |t| t.suspects.is_empty());
    let table = anger_table(&srv, warden);
    assert!(table.by_uuid.is_empty(), "a dimension change drops the anger, it is not parked: {table:?}");
}

/// `PlayerList.remove` removes a logging-out player with `UNLOADED_WITH_PLAYER` and no `unsetRemoved`
/// (`PlayerList`), which `AngerManagement.tick` parks by uuid (`AngerManagement`);
/// `convertFromUuids` restores it when the player rejoins.
#[test]
fn a_suspect_player_that_logs_out_is_parked_and_restored_on_rejoin() {
    let (mut srv, mut c) = boot();
    let warden = summon_warden(&mut srv, &mut c);
    let player = srv.eid(N);
    let uuid = srv.player(N).identity.uuid;
    // Agitated, not ANGRY: an attack target that turns invalid clears its anger directly (`Warden.onTargetInvalid`),
    // which would race the 20-tick sweep this test is about.
    warden::increase_anger_at(&mut srv.server, warden, Some(player), 60, false);
    assert_eq!(anger_table(&srv, warden).suspects.len(), 1);

    c.quit(&mut srv);
    tick_until_anger(&mut srv, warden, 120, "the logged-out player is parked by uuid", |t| {
        t.by_uuid.iter().any(|(u, _)| *u == uuid)
    });
    assert!(anger_table(&srv, warden).suspects.is_empty(), "the offline suspect left the live list");

    let mut c = FakeClient::connect(&mut srv, N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    tick_until_anger(&mut srv, warden, 120, "the rejoined player's anger is restored", |t| {
        t.suspects.iter().any(|s| s.uuid == uuid)
    });
}

/// `LevelMobWorld::mob_removed`: a `HurtByTargetGoal` keeps its own `targetMob` copy. When that attacker is
/// discarded, `TargetGoal.canContinueToUse` fails (`isAlive()` false), the goal releases the TARGET flag, and the
/// zombie's lower-priority player-targeting goal can run. On the frozen snapshot it never did.
#[test]
fn a_zombie_drops_a_discarded_attacker_and_retargets_the_player() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let zombie = srv.summon_eid("minecraft:zombie", 6.5, 201.0, 6.5, "{PersistenceRequired:1b}");
    let skeleton = srv.summon_eid("minecraft:skeleton", 8.5, 201.0, 6.5, "{NoAI:1b,PersistenceRequired:1b}");
    let target_of = |srv: &TestServer| match &srv.server.entity_of(zombie).expect("zombie").data {
        EntData::Mob(m) => m.ai.state.target.map(|t| t.id),
        _ => None,
    };
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:mob_attack");
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, zombie, &src, 1.0, Some(skeleton));
    let mut hunting = false;
    for _ in 0..40 {
        srv.tick();
        if target_of(&srv) == Some(skeleton) {
            hunting = true;
            break;
        }
    }
    assert!(hunting, "the hurt zombie targets its attacker (HurtByTargetGoal)");

    srv.server.remove_entity(skeleton);
    let mut retargeted = false;
    for _ in 0..400 {
        srv.tick();
        if target_of(&srv) == Some(player) {
            retargeted = true;
            break;
        }
    }
    assert!(retargeted, "with the attacker gone the zombie goes for the player (target {:?})", target_of(&srv));
}

// ---------------------------------------------------------------------------
// R6-66: shulker duplicate
// ---------------------------------------------------------------------------

/// Carve a 17x17 arena of one-block air columns separated by stone, so most of a shulker's teleport candidates
/// (`Shulker.teleportSomewhere`, ±8 blocks) are valid, attachable cells.
fn carve_shulker_arena(srv: &mut TestServer) {
    srv.cmd("fill -8 196 -8 8 206 8 minecraft:stone");
    for x in -8..=8 {
        for z in -8..=8 {
            if (x + z) % 2 == 0 {
                srv.cmd(&format!("fill {x} 198 {z} {x} 206 {z} minecraft:air"));
            }
        }
    }
}

fn shulker_eids(srv: &TestServer) -> Vec<i32> {
    srv.eids_of("minecraft:shulker")
}

fn open_shulker(srv: &mut TestServer, eid: i32) {
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Shulker { peek, .. } = &mut m.variant {
                *peek = 30;
            }
        }
    }
}

fn feet(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).expect("entity").feet_pos()
}

/// `baby.snapTo(oldPosition)` (`Shulker`): the copy stands exactly where the parent stood
/// (`oldPosition = this.position()`, the FEET at the block centre).
#[test]
fn the_shulker_duplicate_spawns_at_the_parent_old_position() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 2);
    carve_shulker_arena(&mut srv);
    let parent = srv.summon_eid("minecraft:shulker", 0.5, 201.0, 0.5, "{NoAI:0b,PersistenceRequired:1b}");
    let mut spawned = 0;
    for _ in 0..60 {
        open_shulker(&mut srv, parent);
        let old = feet(&srv, parent);
        let before = shulker_eids(&srv);
        shulker::after_damage(&mut srv.server, parent, true);
        let new: Vec<i32> = shulker_eids(&srv).into_iter().filter(|e| !before.contains(e)).collect();
        for baby in new {
            spawned += 1;
            let at = feet(&srv, baby);
            assert_eq!((at.x, at.y, at.z), (old.x, old.y, old.z), "the copy lands on the parent's old feet position");
            srv.server.remove_entity(baby);
        }
        // Return the parent to a known column so the next round starts from a valid cell.
        if let Some(e) = srv.server.entity_of_mut(parent) {
            e.pos = Vec3::new(0.5, 201.5, 0.5);
        }
        if spawned >= 3 {
            break;
        }
    }
    assert!(spawned >= 1, "the duplicate never spawned in 60 attempts");
}

/// `getEntities(SHULKER, oldAabb.inflate(8.0), Entity::isAlive)` (`Shulker`): a CUBE of shulkers. Five
/// alive shulkers in the corners of the cube (`|dx|, |dz| = 8.5`, nearly 12 blocks away) make
/// `(count - 1) / 5 = 1.0`, so the failure roll always succeeds and no copy ever spawns; a sphere of radius 8 does
/// not reach them, which left the chance at 0 and spawned a copy on every successful teleport.
#[test]
fn the_shulker_duplicate_counts_a_cube_not_a_sphere() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 2);
    carve_shulker_arena(&mut srv);
    let parent = srv.summon_eid("minecraft:shulker", 0.5, 201.0, 0.5, "{NoAI:0b,PersistenceRequired:1b}");
    let mut extras = Vec::new();
    for (x, z) in [(9.0, 9.0), (-8.0, 9.0), (9.0, -8.0), (-8.0, -8.0), (9.0, 0.5)] {
        extras.push(srv.summon_eid("minecraft:shulker", x, 201.0, z, "{NoAI:1b,PersistenceRequired:1b}"));
    }
    let babies_before = shulker_eids(&srv).len();
    let mut teleported = 0;
    for _ in 0..60 {
        open_shulker(&mut srv, parent);
        let old = feet(&srv, parent);
        shulker::after_damage(&mut srv.server, parent, true);
        if feet(&srv, parent) != old {
            teleported += 1;
        }
        if let Some(e) = srv.server.entity_of_mut(parent) {
            e.pos = Vec3::new(0.5, 201.5, 0.5);
        }
    }
    assert!(teleported >= 1, "the parent never teleported, so the test proved nothing");
    assert_eq!(
        shulker_eids(&srv).len(),
        babies_before,
        "six alive shulkers in the cube always fail the duplicate roll (failure chance (6-1)/5 = 1)"
    );
    let _ = extras;
}

/// `Shulker.hurtServer` (`Shulker`): `if (health < max * 0.5 && random.nextInt(4) == 0) teleportSomewhere();
/// else if (hit by a shulker bullet) hitByShulkerBullet();`. A shulker below half health whose teleport roll fails
/// (3 in 4) still duplicates on a bullet hit; the port skipped the duplication below half health altogether.
#[test]
fn a_shulker_below_half_health_still_duplicates_when_the_teleport_roll_fails() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 2);
    carve_shulker_arena(&mut srv);
    let parent = srv.summon_eid("minecraft:shulker", 0.5, 201.0, 0.5, "{NoAI:0b,PersistenceRequired:1b}");
    let mut spawned = 0;
    for _ in 0..200 {
        open_shulker(&mut srv, parent);
        if let Some(e) = srv.server.entity_of_mut(parent) {
            if let EntData::Mob(m) = &mut e.data {
                m.living.health = 5.0;
            }
        }
        let before = shulker_eids(&srv);
        shulker::after_damage(&mut srv.server, parent, true);
        for baby in shulker_eids(&srv).into_iter().filter(|e| !before.contains(e)) {
            spawned += 1;
            srv.server.remove_entity(baby);
        }
        if let Some(e) = srv.server.entity_of_mut(parent) {
            e.pos = Vec3::new(0.5, 201.5, 0.5);
        }
        if spawned >= 2 {
            break;
        }
    }
    assert!(spawned >= 1, "a below-half shulker hit by a bullet never duplicated in 200 attempts");
}

// ---------------------------------------------------------------------------
// R6-97: evoker fangs and allies
// ---------------------------------------------------------------------------

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not a mob"),
    }
}

/// `EvokerFangs.dealDamageTo` returns before the hit when `owner.isAlliedTo(entity)` (`EvokerFangs`):
/// `Evoker.considersEntityAsAlly` (`Evoker`) makes the other illagers allies, so a pillager standing in the
/// fangs is spared while a villager next to it takes the 6.0 hit.
#[test]
fn evoker_fangs_spare_the_evokers_allies() {
    let (mut srv, _c) = boot();
    let evoker = srv.summon_eid("minecraft:evoker", 6.5, 201.0, 6.5, "{NoAI:1b,PersistenceRequired:1b}");
    let pillager = srv.summon_eid("minecraft:pillager", 8.5, 201.0, 6.5, "{NoAI:1b,PersistenceRequired:1b}");
    let villager = srv.summon_eid("minecraft:villager", 10.5, 201.0, 6.5, "{NoAI:1b,PersistenceRequired:1b}");
    let (pillager_before, villager_before) = (mob_health(&srv, pillager), mob_health(&srv, villager));
    for x in [8.5, 10.5] {
        let fangs = beichen_server::gameplay::entities::spawn_entity(
            &mut srv.server,
            LevelId::OVERWORLD,
            EntData::EvokerFangs { warmup: -7, life: 14, sent_spike_event: true, owner: Some(evoker) },
            Vec3::new(x, 201.4, 6.5),
            Vec3::ZERO,
            0.0,
            0.0,
            None,
        );
        beichen_server::gameplay::mobs::illager::tick_fangs(&mut srv.server, fangs);
    }
    assert_eq!(mob_health(&srv, pillager), pillager_before, "the evoker's fangs spare an illager ally");
    assert!(mob_health(&srv, villager) < villager_before, "the same fangs hurt a villager ({villager_before} -> {})", mob_health(&srv, villager));
}

// ---------------------------------------------------------------------------
// Shulker.hurtServer through the real damage path (`hurt_mob`)
// ---------------------------------------------------------------------------

fn projectile_source(damage_type: &str, direct: &'static str) -> mc_rules::damage::DamageSource<'static> {
    let mut src = beichen_server::gameplay::health::mk_simple_source(damage_type);
    src.direct = Some(mc_rules::enchant::EntityQuery { entity_type_name: Some(direct), ..Default::default() });
    src
}

fn set_shulker_state(srv: &mut TestServer, eid: i32, peek: u8, health: f32) {
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Shulker { peek: p, .. } = &mut m.variant {
                *p = peek;
            }
            m.living.health = health;
            // No invulnerability frames between the repeated hits.
            m.living.damage_cooldown_time = 0;
            m.living.last_hurt = 0.0;
        }
    }
}

/// `Shulker.hurtServer`'s closed gate (`Shulker`): an arrow against a closed shulker returns false and
/// deals nothing; an open one takes the hit.
#[test]
fn an_arrow_does_not_hurt_a_closed_shulker() {
    let (mut srv, _c) = boot();
    let shulker_eid = srv.summon_eid("minecraft:shulker", 6.5, 201.0, 6.5, "{NoAI:1b,PersistenceRequired:1b}");
    set_shulker_state(&mut srv, shulker_eid, 0, 30.0);
    let arrow = projectile_source("minecraft:arrow", "minecraft:arrow");
    let landed = beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, shulker_eid, &arrow, 4.0, None);
    assert!(!landed, "hurtServer returns false for an arrow against a closed shulker");
    assert_eq!(mob_health(&srv, shulker_eid), 30.0, "a closed shulker takes no arrow damage");

    set_shulker_state(&mut srv, shulker_eid, 30, 30.0);
    assert!(beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, shulker_eid, &arrow, 4.0, None));
    assert!(mob_health(&srv, shulker_eid) < 30.0, "an open shulker is hurt by the same arrow");
}

/// `if (health < max * 0.5 && random.nextInt(4) == 0) teleportSomewhere()` (`Shulker`) on a landed player hit.
#[test]
fn a_shulker_below_half_health_teleports_when_a_player_hits_it() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 2);
    carve_shulker_arena(&mut srv);
    let player = srv.eid(N);
    let parent = srv.summon_eid("minecraft:shulker", 0.5, 201.0, 0.5, "{NoAI:0b,PersistenceRequired:1b}");
    let hit = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    let mut teleported = 0;
    for _ in 0..200 {
        set_shulker_state(&mut srv, parent, 30, 5.0);
        if let Some(e) = srv.server.entity_of_mut(parent) {
            e.pos = Vec3::new(0.5, 201.5, 0.5);
        }
        beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, parent, &hit, 1.0, Some(player));
        if feet(&srv, parent) != Vec3::new(0.5, 201.0, 0.5) {
            teleported += 1;
        }
    }
    assert!(teleported >= 1, "a below-half shulker never teleported in 200 player hits");
}

/// Hits `parent` with shulker bullets (the `ShulkerBullet.onHitEntity` source: `mob_projectile`, direct entity the
/// bullet) and returns the number of copies that appeared.
fn bullet_hits(srv: &mut TestServer, parent: i32, attempts: usize) -> usize {
    let bullet = projectile_source("minecraft:mob_projectile", "minecraft:shulker_bullet");
    let mut copies = 0;
    for _ in 0..attempts {
        set_shulker_state(srv, parent, 30, 30.0);
        if let Some(e) = srv.server.entity_of_mut(parent) {
            e.pos = Vec3::new(0.5, 201.5, 0.5);
        }
        let before = shulker_eids(srv);
        beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, parent, &bullet, 4.0, None);
        for baby in shulker_eids(srv).into_iter().filter(|e| !before.contains(e)) {
            copies += 1;
            srv.server.remove_entity(baby);
        }
    }
    copies
}

/// `hitByShulkerBullet` (`Shulker`): a bullet hit on an open shulker above half health duplicates it.
#[test]
fn a_shulker_bullet_hit_can_duplicate_a_shulker() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 2);
    carve_shulker_arena(&mut srv);
    let parent = srv.summon_eid("minecraft:shulker", 0.5, 201.0, 0.5, "{NoAI:0b,PersistenceRequired:1b}");
    assert!(bullet_hits(&mut srv, parent, 150) >= 1, "a bullet hit never duplicated the shulker in 150 attempts");
}

/// The `(count - 1) / 5` cap from R6-66 holds through the real path: five more alive shulkers in the cube always
/// fail the roll.
#[test]
fn a_crowded_shulker_never_duplicates_from_a_bullet_hit() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 2);
    carve_shulker_arena(&mut srv);
    let parent = srv.summon_eid("minecraft:shulker", 0.5, 201.0, 0.5, "{NoAI:0b,PersistenceRequired:1b}");
    for (x, z) in [(9.0, 9.0), (-8.0, 9.0), (9.0, -8.0), (-8.0, -8.0), (9.0, 0.5)] {
        srv.summon_eid("minecraft:shulker", x, 201.0, z, "{NoAI:1b,PersistenceRequired:1b}");
    }
    assert_eq!(bullet_hits(&mut srv, parent, 100), 0, "six alive shulkers in the cube always fail the duplicate roll");
}

/// `Shulker.hurtServer` calls `super.hurtServer` first, which already ran `die()` for a lethal hit, and
/// `teleportSomewhere()` is gated by `isAlive()` (`Shulker`): a killing blow never teleports or duplicates.
/// In the port the tail runs before `die()` with health already 0, so health <= 0 has to read as not alive.
#[test]
fn a_lethal_hit_never_teleports_or_duplicates_a_shulker() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 2);
    carve_shulker_arena(&mut srv);
    let player = srv.eid(N);
    let hit = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    let bullet = projectile_source("minecraft:mob_projectile", "minecraft:shulker_bullet");
    let start = Vec3::new(0.5, 201.0, 0.5);
    for i in 0..150 {
        let victim = srv.summon_eid("minecraft:shulker", 0.5, 201.0, 0.5, "{NoAI:0b,PersistenceRequired:1b}");
        // Below half health, so the 1-in-4 teleport roll runs; the hit kills (3 health, 4 damage).
        set_shulker_state(&mut srv, victim, 30, 3.0);
        let before = shulker_eids(&srv);
        if i % 2 == 0 {
            beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, victim, &hit, 4.0, Some(player));
        } else {
            beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, victim, &bullet, 4.0, None);
        }
        assert_eq!(mob_health(&srv, victim), 0.0, "the hit is lethal");
        assert_eq!(feet(&srv, victim), start, "a killing blow leaves the shulker where it died (attempt {i})");
        let copies: Vec<i32> = shulker_eids(&srv).into_iter().filter(|e| !before.contains(e)).collect();
        assert!(copies.is_empty(), "a lethal hit never duplicates the shulker (attempt {i})");
        srv.server.remove_entity(victim);
    }
}
