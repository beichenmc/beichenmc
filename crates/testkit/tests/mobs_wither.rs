//! Wither boss behaviour (port of `WitherBoss` + `WitherSkullBlock`).
//!
//! - `WitherSkullBlock.checkSpawn` (`WitherSkullBlock`): the
//!   `^^^ / ### / ~#~` soul-sand + skull pattern forms an invulnerable wither
//!   (`makeInvulnerable`) with a `ServerBossEvent`.
//! - `WitherBoss.customServerAiStep`: the invulnerability
//!   countdown heals and ends in the power-7 explosion, then the heads fire
//!   `WitherSkull` projectiles (`performRangedAttack`).
//! - `WitherSkull.onHitEntity` / `onHit` (`WitherSkull`): 8.0
//!   `wither_skull` damage with a living owner, power-1.0 explosion, discard.

use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "WitherT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn wither_eid(srv: &TestServer) -> Option<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:wither" && !e.removed)
        .map(|e| e.eid)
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

/// Build the `^^^ / ### / ~#~` pattern with `setblock` and run the same
/// `check_spawn` the block-placement hook calls.
#[test]
fn wither_forms_from_the_skull_pattern() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let y = 205;
    // The T of soul sand: 3 cells at y, 1 below the centre.
    for x in 4..=6 {
        let out = srv.cmd(&format!("setblock {x} {y} 4 minecraft:soul_sand"));
        assert!(!out.contains("Failed"), "soul sand setblock: {out}");
    }
    srv.cmd(&format!("setblock 5 {} 4 minecraft:soul_sand", y - 1));
    // The three skulls on top.
    for x in 4..=6 {
        let out = srv.cmd(&format!("setblock {x} {} 4 minecraft:wither_skeleton_skull", y + 1));
        assert!(!out.contains("Failed"), "skull setblock: {out}");
    }
    c.sync(&mut srv, 2);
    assert_eq!(wither_eid(&srv), None, "no wither before the pattern check");

    // `WitherSkullBlock.checkSpawn` — the same call the placement hook makes.
    let spawned = beichen_server::gameplay::mobs::wither::check_spawn(
        &mut srv.server,
        LevelId(0),
        BlockPos::new(6, y + 1, 4),
    );
    assert!(spawned, "the pattern did not spawn a wither");
    let eid = wither_eid(&srv).expect("wither entity");
    // `makeInvulnerable` (`WitherSkullBlock`): 220 ticks, health
    // max/3, boss bar progress 0.
    let invul = match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => match m.variant {
            beichen_player::entity::living::MobVariant::Wither { invulnerable_ticks, .. } => {
                Some(invulnerable_ticks)
            }
            _ => None,
        },
        _ => None,
    };
    assert_eq!(invul, Some(220), "fresh wither is invulnerable for 220 ticks");
    assert!(
        srv.server.players.wither_bars.contains_key(&eid),
        "the wither's boss bar was not created"
    );
    // The pattern blocks were cleared (`clearPatternBlocks`).
    for x in 4..=6 {
        assert_eq!(
            srv.block_name(BlockPos::new(x, y + 1, 4)),
            "minecraft:air",
            "pattern skull cleared"
        );
        assert_eq!(
            srv.block_name(BlockPos::new(x, y, 4)),
            "minecraft:air",
            "pattern soul sand cleared"
        );
    }
}

/// `MobVariant::Wither`'s `invulnerable_ticks`.
fn invuln_ticks(srv: &TestServer, eid: i32) -> i32 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => match m.variant {
            beichen_player::entity::living::MobVariant::Wither {
                invulnerable_ticks, ..
            } => invulnerable_ticks,
            _ => panic!("not a wither"),
        },
        _ => panic!("missing wither {eid}"),
    }
}

/// Surviving dirt cells of the 18-cell wall plane (y 201..=206, z -1..=1) at `x`.
fn dirt_wall_survivors(srv: &TestServer, x: i32) -> usize {
    let mut survivors = 0;
    for y in 201..=206 {
        for z in -1..=1 {
            if srv.block_name(BlockPos::new(x, y, z)) == "minecraft:dirt" {
                survivors += 1;
            }
        }
    }
    survivors
}

/// Frozen-oracle regression: a plain `/summon minecraft:wither` (no NBT)
/// measures `Invul=0`, Health `300.0f` — the command path carries no spawn
/// shield, so there is no shield-expiry blast. (The 220-tick shield is the
/// skull-pattern spawn's `makeInvulnerable`, and an explicit `{Invul:220}`.)
/// A fresh-wither default of 220 made a plain summon blast where the oracle
/// never does. AI is frozen after the spawn-state asserts so head fire
/// cannot muddy the 300-tick wall check; the discriminating asserts are the
/// spawn state itself.
#[test]
fn a_plain_summoned_wither_has_no_spawn_shield_and_never_blasts() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("gamerule mob_griefing true");
    let out = srv.cmd("fill 12 201 -1 12 206 1 minecraft:dirt");
    assert!(!out.contains("Failed"), "near fill: {out}");
    let out = srv.cmd("fill -10 201 -1 -10 206 1 minecraft:dirt");
    assert!(!out.contains("Failed"), "remote fill: {out}");
    let out = srv.cmd("summon minecraft:wither 8.5 201.0 0.5");
    assert!(out.contains("Summoned"), "wither summon: {out}");
    let eid = wither_eid(&srv).expect("wither entity");
    assert_eq!(invuln_ticks(&srv, eid), 0, "plain summon carries no spawn shield");
    assert_eq!(health(&srv, eid), 300.0, "plain summon spawns at full health");
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            m.no_ai = true;
        }
    }
    srv.tick_n(300);
    assert_eq!(dirt_wall_survivors(&srv, 12), 18, "no shield, no spawn blast");
    assert_eq!(dirt_wall_survivors(&srv, -10), 18, "remote patch intact");
}

#[test]
fn no_ai_freezes_wither_spawn_shield_and_healing() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:wither 8.5 201.0 0.5 {NoAI:1b,Health:100.0f,Invul:220}");
    let eid = wither_eid(&srv).expect("wither entity");
    srv.tick_n(25);
    assert_eq!(invuln_ticks(&srv, eid), 220);
    assert_eq!(health(&srv, eid), 100.0);
}

/// An explicit `{Invul:220}` summon does carry the shield: it counts down
/// with the wall intact, and its expiry is the power-7 blast
/// (`customServerAiStep` → `ServerLevel.explode(..., MOB)`) that tears into
/// the dirt wall 3.5 blocks east, while a matching patch beyond blast reach
/// is untouched. Together with the plain-summon test above this pins the
/// blast to the explicit shield, not to fresh construction or ambient
/// wither destruction.
#[test]
fn a_wither_summoned_with_explicit_invul_220_blasts_when_the_shield_expires() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("gamerule mob_griefing true");
    // Near patch east of the summon point, remote patch west beyond reach.
    let out = srv.cmd("fill 12 201 -1 12 206 1 minecraft:dirt");
    assert!(!out.contains("Failed"), "near fill: {out}");
    let out = srv.cmd("fill -10 201 -1 -10 206 1 minecraft:dirt");
    assert!(!out.contains("Failed"), "remote fill: {out}");
    let out = srv.cmd(r#"summon minecraft:wither 8.5 201.0 0.5 {Invul:220}"#);
    assert!(out.contains("Summoned"), "wither summon: {out}");
    let eid = wither_eid(&srv).expect("wither entity");
    assert_eq!(invuln_ticks(&srv, eid), 220, "explicit Invul:220 shield");
    assert_eq!(health(&srv, eid), 300.0, "explicit-tag summon spawns at full health");

    // Shield still up: nothing has blasted yet.
    srv.tick_n(100);
    assert!(invuln_ticks(&srv, eid) > 0, "still invulnerable at tick 100");
    assert_eq!(dirt_wall_survivors(&srv, 12), 18, "no blast before the shield ends");

    // Shield expiry (220 ticks) fires the blast.
    srv.tick_n(160);
    assert_eq!(invuln_ticks(&srv, eid), 0, "shield expired");
    assert!(dirt_wall_survivors(&srv, 12) < 18, "spawn blast tore into the near wall");
    assert_eq!(dirt_wall_survivors(&srv, -10), 18, "remote patch beyond blast reach intact");
}

/// A direct summon (`Invul:0`) with a target: the heads fire `WitherSkull`s
/// that damage it.
///
/// The target is resolved by its tag: natural spawns are on, and the old
/// `find` for the first `minecraft:zombie` sometimes returned a natural
/// zombie (2 of 30 CI runs on 2026-11-11 failed with `20 -> 20`, the
/// summoned one has 200). It is also one the wither picks:
/// `LIVING_ENTITY_SELECTOR` (`WitherBoss`) skips `#wither_friends` =
/// `#undead`, so a zombie was only hit by skulls aimed at the player. A pig
/// with no AI, with the player in creative, is the nearest valid target and
/// does not move out of the line of fire.
#[test]
fn wither_shoots_skulls_at_a_target() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 4);
    let out = srv.cmd(
        r#"summon minecraft:wither 8.5 201.0 0.5 {Tags:["t"],Invul:0}"#,
    );
    assert!(out.contains("Summoned"), "wither summon: {out}");
    let eid = wither_eid(&srv).expect("wither entity");
    let target = srv.summon_tagged(
        "pig",
        2.5,
        201.0,
        0.5,
        "t",
        r#"{NoAI:1b,Health:200.0f,attributes:[{id:"minecraft:max_health",base:200.0}]}"#,
    );
    c.sync(&mut srv, 4);

    let before = health(&srv, target);
    let mut saw_skull = false;
    let mut lowest = before;
    for _ in 0..300 {
        srv.tick();
        if srv
            .server
            .overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::WitherSkull { .. }) && !e.removed)
        {
            saw_skull = true;
        }
        lowest = lowest.min(health(&srv, target));
        if saw_skull && lowest < before {
            break;
        }
    }
    assert!(saw_skull, "the wither never fired a wither skull");
    assert!(
        lowest < before,
        "the wither skull did not damage the pig ({before} -> {lowest})"
    );
    // The boss bar tracks the wither.
    assert!(srv.server.players.wither_bars.contains_key(&eid));
    // Death drops the bar (`die` → remove_bar).
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:generic");
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 400.0, None);
    assert!(
        !srv.server.players.wither_bars.contains_key(&eid),
        "the boss bar survived the wither's death"
    );
}

/// `WitherSkull.onHitEntity`'s wither effect: a normal-difficulty hit applies
/// Wither I for 10 s (`WitherSkull`).
#[test]
fn wither_skull_applies_the_wither_effect_on_normal() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.settle_entities();
    // `WitherSkull.onHitEntity`'s wither duration is difficulty-driven
    // : normal → 10 s.
    srv.server.core.config.difficulty = "normal".to_string();
    // Resolve the zombie by its tag: a naturally spawned zombie (`spawn_monsters`
    // allows them) must not be the target. `summon_tagged` docs, harness.rs.
    let zombie = srv.summon_tagged(
        "zombie",
        2.5,
        201.0,
        0.5,
        "t",
        r#"{Health:200.0f,attributes:[{id:"minecraft:max_health",base:200.0}]}"#,
    );
    // A wither skull aimed straight at the zombie from ~1 block away at its
    // centre height (the stored position is the physics centre).
    let zpos = srv.server.entity_of(zombie).expect("zombie").pos;
    let eid = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        LevelId(0),
        EntData::WitherSkull {
            owner: None,
            dangerous: false,
        },
        Vec3::new(zpos.x + 1.0, zpos.y, zpos.z),
        Vec3::new(-0.35, 0.0, 0.0),
        0.0,
        0.0,
        None,
    );
    assert!(eid > 0, "skull spawned");
    let wither_id = mc_rules::effects::MobEffect::from_name("minecraft:wither").map(|e| e.id);
    let before = health(&srv, zombie);
    let mut withered = false;
    let mut saw_hit = false;
    let mut lowest = before;
    for _ in 0..80 {
        srv.tick();
        lowest = lowest.min(health(&srv, zombie));
        if lowest < before {
            saw_hit = true;
        }
        let has = srv
            .server
            .entity_of(zombie)
            .map(|e| match &e.data {
                EntData::Mob(m) => m
                    .living
                    .effects
                    .keys()
                    .any(|k| Some(*k) == wither_id),
                _ => false,
            })
            .unwrap_or(false);
        if has {
            withered = true;
            break;
        }
    }
    assert!(
        saw_hit,
        "the skull never damaged the zombie ({before} -> {lowest})"
    );
    assert!(
        withered,
        "the wither skull did not apply the wither effect (health {before} -> {lowest})"
    );
}

// --- idle-head counters: difficulty gate -----------------------------------

/// `MobVariant::Wither`'s `idleHeadUpdates[2]`.
fn idle_counters(srv: &TestServer, eid: i32) -> [i32; 2] {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => match m.variant {
            beichen_player::entity::living::MobVariant::Wither {
                idle_head_updates, ..
            } => idle_head_updates,
            _ => panic!("not a wither"),
        },
        _ => panic!("missing wither {eid}"),
    }
}

/// Set the wither up so both side heads roll on the next step, with no head
/// target and no main-head shot.
fn arm_head_rolls(srv: &mut TestServer, eid: i32, idle: [i32; 2]) {
    let e = srv.server.entity_of_mut(eid).expect("wither");
    let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
    let beichen_player::entity::living::MobVariant::Wither {
        next_head_update,
        idle_head_updates,
        target_a,
        target_b,
        target_c,
        main_head_update,
        ..
    } = &mut m.variant
    else {
        panic!("not a wither")
    };
    // Both `tickCount >= nextHeadUpdate[i - 1]` gates pass.
    *next_head_update = [0, 0];
    *idle_head_updates = idle;
    // No head target, so the step takes the idle branch.
    *target_a = 0;
    *target_b = 0;
    *target_c = 0;
    // Silence the folded main-head `RangedAttackGoal` shot, so every
    // `WitherSkull` counted below came from a side head.
    *main_head_update = i32::MAX;
}

fn skull_count(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::WitherSkull { .. }) && !e.removed)
        .count()
}

/// `WitherBoss.customServerAiStep`'s idle-shot counters (`WitherBoss`):
/// `(difficulty == NORMAL || difficulty == HARD) && this.idleHeadUpdates[i - 1]++ > 15`.
/// Java's `&&` short-circuits, so off normal/hard the post-increment never
/// runs: the counters do not rise and no idle shot is drawn. A port that
/// increments one level out (the reported bug) banks idle shots on easy that
/// fire the instant the difficulty returns to normal.
#[test]
fn wither_idle_head_counters_only_run_on_normal_and_hard() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:wither 8.5 201.0 8.5 {Tags:["t"],Invul:0}"#);
    assert!(out.contains("Summoned"), "wither summon: {out}");
    let eid = wither_eid(&srv).expect("wither entity");

    // Easy: the counter is not touched at all.
    srv.server.core.config.difficulty = "easy".to_string();
    arm_head_rolls(&mut srv, eid, [0, 0]);
    beichen_server::gameplay::mobs::wither::pre_tick(&mut srv.server, eid);
    assert_eq!(
        idle_counters(&srv, eid),
        [0, 0],
        "easy: `idleHeadUpdates[i - 1]++` sits inside the normal/hard check"
    );

    // Easy, counter already past the threshold: vanilla neither fires nor
    // consumes the shot's RNG draws.
    arm_head_rolls(&mut srv, eid, [16, 16]);
    let before = skull_count(&srv);
    beichen_server::gameplay::mobs::wither::pre_tick(&mut srv.server, eid);
    assert_eq!(
        skull_count(&srv),
        before,
        "easy: no idle head shot may be fired"
    );
    assert_eq!(
        idle_counters(&srv, eid),
        [16, 16],
        "easy: the counter must be left where it was"
    );

    // Normal: one roll counts once, and the compare reads the
    // pre-increment value (`++ > 15`), so 16 fires on this roll.
    srv.server.core.config.difficulty = "normal".to_string();
    arm_head_rolls(&mut srv, eid, [0, 0]);
    beichen_server::gameplay::mobs::wither::pre_tick(&mut srv.server, eid);
    assert_eq!(idle_counters(&srv, eid), [1, 1], "normal: one roll, one count");

    arm_head_rolls(&mut srv, eid, [16, 16]);
    let before = skull_count(&srv);
    beichen_server::gameplay::mobs::wither::pre_tick(&mut srv.server, eid);
    assert_eq!(
        skull_count(&srv) - before,
        2,
        "normal: both idle heads fire at 16 (the 17th roll, pre-increment compare)"
    );
    assert_eq!(
        idle_counters(&srv, eid),
        [0, 0],
        "normal: a fired idle shot resets its counter"
    );
}
