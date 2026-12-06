//! `Witch.performRangedAttack`'s raider branch and `Witch.registerGoals`'
//! heal search (`Witch`,
//! `NearestHealableRaiderTargetGoal`,
//! `NearestAttackableWitchTargetGoal`).
//!
//! What this exercises, each with its vanilla citation:
//! 1. `if (target instanceof Raider)` (`Witch`) is the RAIDER
//!    FAMILY, not just witches — a witch splashing a vindicator heals it.
//! 2. `potion = health <= 4.0F ? HEALING : REGENERATION`, then
//!    `this.setTarget(null)` (`Witch`).
//! 3. `Witch.aiStep`'s `attackPlayersGoal.setCanAttack(cooldown <= 0)`
//!    (`Witch`) gates the player goal on the heal goal's
//!    `reducedTickDelay(200)` cooldown.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::health;
use beichen_server::gameplay::mobs::witch;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::item::DataComponent;

const N: &str = "WitchHeal";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    (srv, c)
}

/// `/summon` with NBT and the new eid (the store diff, so the arena's own
/// natural population cannot confuse the lookup).
fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64, nbt: &str) -> i32 {
    srv.summon_eid(kind, x, y, z, nbt)
}

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not a mob"),
    }
}

/// Every splash potion the witch has in flight, oldest first.
fn witch_potions(srv: &TestServer, witch: i32) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| {
            matches!(
                &e.data,
                EntData::Throwable {
                    kind: ThrowableKind::ThrownPotion,
                    owner: Some(o),
                    ..
                } if *o == witch
            )
        })
        .map(|e| e.eid)
        .collect()
}

/// `PotionContents.createItemStack(Items.SPLASH_POTION, potion)`'s potion
/// name (`Witch`) — `minecraft:potion` entry name.
fn potion_name(srv: &TestServer, potion_eid: i32) -> Option<String> {
    let EntData::Throwable { stack, .. } = &srv.server.entity_of(potion_eid)?.data else {
        return None;
    };
    let DataComponent::PotionContents(c) = stack.patch.get_named("potion_contents")? else {
        return None;
    };
    mc_data::registry::entry_name("minecraft:potion", c.potion?).map(String::from)
}

/// `Witch.performRangedAttack` (`Witch`): a raider target is
/// HEALED rather than splashed with an offensive potion, and the potion is
/// REGENERATION above the 4 HP cut-off.
///
/// Vanilla's branch is `target instanceof Raider` — the family. Before this
/// port the branch compared `mob.type_name() == "minecraft:witch"`, so a
/// vindicator took the slowness/harming path instead.
#[test]
fn a_witch_heals_a_vindicator_not_just_another_witch() {
    let (mut srv, _c) = boot();
    let witch = summon(&mut srv, "witch", 0.5, 201.0, 0.5, "");
    // Two blocks away: `dist >= 8.0` and `dist <= 3.0` both miss, so the only
    // branch that can fire is the `instanceof Raider` one.
    let vindicator = summon(&mut srv, "vindicator", 2.5, 201.0, 0.5, "{NoAI:1b}");
    srv.tick();
    let before = mob_health(&srv, vindicator);
    assert!(before > 4.0, "the vindicator starts above the heal cut-off ({before})");

    witch::throw_potion(&mut srv.server, witch, vindicator);
    let pots = witch_potions(&srv, witch);
    assert_eq!(pots.len(), 1, "the witch threw one splash potion");
    assert_eq!(
        potion_name(&srv, pots[0]).as_deref(),
        Some("minecraft:regeneration"),
        "a raider above 4 HP gets REGENERATION — Witch"
    );
    // `this.setTarget(null)` runs with the potion pick, before the
    // projectile spawns.
    let target = srv.server.entity_of(witch).and_then(|e| match &e.data {
        EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
        _ => None,
    });
    assert_eq!(target, None, "the witch clears its heal target — Witch");

    // The potion entity carries the chosen potion's `potion_contents`
    // (`Witch`); the flight/impact half is `potions_mobs`'s
    // `splash_healing_heals_cow_and_harms_undead`.
}

/// `Witch`: `health <= 4.0F` → HEALING for a raider; a healthy
/// non-raider at 2 blocks falls through to POISON.
#[test]
fn a_hurt_raider_gets_healing_while_a_player_gets_poison() {
    let (mut srv, _c) = boot();
    let witch = summon(&mut srv, "witch", 0.5, 201.0, 0.5, "");
    let pillager = summon(&mut srv, "pillager", 2.5, 201.0, 0.5, "{NoAI:1b,Health:3f}");
    srv.tick();
    assert!(mob_health(&srv, pillager) <= 4.0, "the pillager is under the heal cut-off");

    witch::throw_potion(&mut srv.server, witch, pillager);
    let pots = witch_potions(&srv, witch);
    assert_eq!(pots.len(), 1, "the witch threw one splash potion");
    assert_eq!(
        potion_name(&srv, pots[0]).as_deref(),
        Some("minecraft:healing"),
        "a raider at or below 4 HP gets HEALING — Witch"
    );

    // The viewer stands 2 blocks from the witch at full health: vanilla falls
    // through the raider branch to `target.getHealth() >= 8.0F &&
    // !hasEffect(POISON)` → POISON (`Witch`). The port now
    // resolves a player target, so a second potion IS thrown — the assertion
    // is the potion vanilla picks, not a no-op.
    let player = srv.eid(N);
    witch::throw_potion(&mut srv.server, witch, player);
    let pots = witch_potions(&srv, witch);
    assert_eq!(pots.len(), 2, "the player throw spawns a second potion");
    assert_eq!(
        potion_name(&srv, pots[1]).as_deref(),
        Some("minecraft:poison"),
        "a healthy player at close range gets POISON — Witch"
    );
}

/// `Witch.aiStep` (`Witch`):
/// `healRaidersGoal.decrementCooldown(); attackPlayersGoal.setCanAttack(
/// healRaidersGoal.getCooldown() <= 0);`. The heal goal arms the counter at
/// `reducedTickDelay(200)` = 100 on `start`
/// (`NearestHealableRaiderTargetGoal`, `Goal`), so in
/// an active raid with raiders to heal the pair must alternate.
#[test]
fn the_witch_heal_cooldown_gates_the_player_target_goal() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 6);
    // A claimed bell POI is a village for `sectionsToVillage`.
    srv.cmd("setblock 0 200 0 minecraft:bell");
    let claimed = srv
        .server
        .level_mut(LevelId::OVERWORLD)
        .poi
        .take(|t| t.name == "minecraft:meeting", |_, _| true, BlockPos::new(0, 200, 0), 8);
    assert!(claimed.is_some(), "the bell POI is claimed");

    let witch = summon(&mut srv, "witch", 6.5, 201.0, 6.5, "");
    srv.tick();
    // `Raider.finalizeSpawn`'s `setCanJoinRaid(!isWITCH || reason != NATURAL)`
    // leaves a `/summon`ed witch joinable through the explicit command; the
    // raid's own join then sets `raid_id`.
    if let Some(e) = srv.server.entity_of_mut(witch)
        && let EntData::Mob(mob) = &mut e.data
        && let Some(r) = beichen_server::gameplay::raids::raider_mut(mob)
    {
        r.can_join_raid = true;
    }

    let player = srv.eid(N);
    let omen = mc_rules::effects::MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
    health::apply_effect(
        &mut srv.server,
        player,
        mc_rules::effects::MobEffectInstance::with_details(omen, 600, 0, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
    beichen_server::gameplay::raids::raid_omen_expired(&mut srv.server, player);
    health::remove_effect(&mut srv.server, player, omen.id);

    // Wave 1 after the 300-tick pre-raid cooldown; the wave's raiders are the
    // witch's patients, and `Raider.aiStep` attaches a joinable witch.
    let mut joined = false;
    for _ in 0..420 {
        srv.tick();
        let in_raid = srv
            .server
            .entity_of(witch)
            .map(|e| match &e.data {
                EntData::Mob(mob) => beichen_server::gameplay::raids::raider(mob)
                    .and_then(|r| r.raid_id)
                    .is_some(),
                _ => false,
            })
            .unwrap_or(false);
        if in_raid {
            joined = true;
            break;
        }
    }
    assert!(joined, "the witch joined the active raid (`Raider.aiStep`)");

    // `Witch.aiStep`'s exact relation, tick by tick, with the counter armed
    // by hand: `healRaidersGoal.decrementCooldown()` then
    // `setCanAttack(getCooldown() <= 0)` (`Witch`). The heal
    // goal's own `start` arms the counter at `reducedTickDelay(200)` = 100
    // (`NearestHealableRaiderTargetGoal`), which the mc-ai acceptance
    // test `nearest_healable_raider_goal_targets_raiders_but_not_witches`
    // pins; here the goal's *gating* of the player goal is what matters, and
    // the witch's own `can_use` only fires when a patient is in range.
    for start in [100i32, 2, 1, 0] {
        if let Some(e) = srv.server.entity_of_mut(witch)
            && let EntData::Mob(mob) = &mut e.data
        {
            mob.ai.state.witch_heal_cooldown = start;
        }
        let mut previous = start;
        for _ in 0..3 {
            srv.tick();
            let (cooldown, can_attack) = srv
                .server
                .entity_of(witch)
                .map(|e| match &e.data {
                    EntData::Mob(mob) => {
                        (mob.ai.state.witch_heal_cooldown, mob.ai.state.witch_can_attack_players)
                    }
                    _ => panic!("witch is a mob"),
                })
                .expect("witch alive");
            // `decrementCooldown()` runs before the read, so the counter
            // drops by at least one per tick; `setCanAttack` follows it.
            assert!(
                cooldown <= previous,
                "decrementCooldown() — Witch (start {start}: {previous} -> {cooldown})"
            );
            assert_eq!(
                can_attack,
                cooldown <= 0,
                "attackPlayersGoal.setCanAttack(cooldown <= 0) — Witch (start {start}, cooldown {cooldown})"
            );
            previous = cooldown;
        }
    }
}

/// `Witch.registerGoals` (`Witch`): the witch's selectors hold the
/// `Raider.registerGoals` set, the heal goal and the player-attack goal at the
/// vanilla priorities.
#[test]
fn a_witch_registers_the_heal_and_attack_goals() {
    let (mut srv, _c) = boot();
    let witch = summon(&mut srv, "witch", 0.5, 201.0, 0.5, "");
    srv.tick();
    let (goal_count, target_count) = srv
        .server
        .entity_of(witch)
        .map(|e| match &e.data {
            EntData::Mob(mob) => (mob.ai.goals.available.len(), mob.ai.targets.available.len()),
            _ => (0, 0),
        })
        .expect("witch alive");
    // `Raider.registerGoals` (4) + `Witch.registerGoals`'s float, ranged
    // attack, stroll, look-at-player and random-look = 9 (`Witch`).
    assert_eq!(goal_count, 9, "Witch.registerGoals goal set (Witch)");
    // `HurtByTargetGoal` + `NearestHealableRaiderTargetGoal` +
    // `NearestAttackableWitchTargetGoal` (`Witch`).
    assert_eq!(
        target_count, 3,
        "HurtByTargetGoal, NearestHealableRaiderTargetGoal, NearestAttackableWitchTargetGoal — Witch"
    );
}
