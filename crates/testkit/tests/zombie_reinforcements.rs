//! `Zombie.hurtServer`'s reinforcement roll and the leader bonus of `Zombie.handleAttributes`
//! (`Zombie`).
//!
//! A HARD hit on a zombie with a target and a chance of 1.0 summons one zombie of the same type. The spot is
//! `Mth.nextInt(random, 7, 40) * Mth.nextInt(random, -1, 1)` per axis from the caller, placed on the block corner
//! (`setPos`), more than 7 blocks from every player. The caller pays `-0.05` on its own chance and the callee pays
//! `-0.05` on its own, and the callee targets the same entity.

use beichen_player::GAMEMODE_CREATIVE;
use beichen_server::entity::store::EntData;
use beichen_server::gameplay::mobs::{self, zombie};
use beichen_server::gameplay::spawning::{difficulty_instance, finalize_spawn};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_rules::attributes::{ModifierOp, SPAWN_REINFORCEMENTS_CHANCE};

const N: &str = "ReinBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 8);
    srv.cmd("forceload add -48 -48 48 48");
    srv.cmd("fill -47 199 -47 47 199 47 minecraft:stone");
    srv.cmd("fill -47 200 -47 47 200 47 minecraft:stone");
    srv.cmd("fill -47 201 -47 47 215 47 minecraft:air");
    srv.cmd("gamerule advance_time false");
    srv.cmd("time set 18000");
    srv.cmd("gamerule spawn_mobs true");
    srv.cmd("difficulty hard");
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    srv.wait_client_loaded(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.tick_n(20);
    (srv, c)
}

/// The spawn-reinforcement chance of a live mob, or `None` when it is not a mob.
fn chance_of(srv: &TestServer, eid: i32) -> Option<f64> {
    let e = srv.server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    Some(mob.living.attributes.value_now("spawn_reinforcements"))
}

/// `Zombie.hurtServer` on a HARD hit summons one reinforcement at a block corner, more than 7 blocks from the player,
/// targets the player, and charges both zombies by `-0.05`.
#[test]
fn hard_hit_summons_one_reinforcement_at_a_block_corner_with_charges() {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let zombie_eid = srv.summon_plain("minecraft:zombie", 20.5, 201.0, 0.5);
    // Chance 1.0: `random.nextFloat() < 1.0` always holds (`Zombie`).
    if let Some(EntData::Mob(mob)) = srv.server.entity_of_mut(zombie_eid).map(|e| &mut e.data) {
        mob.living.attributes.ensure(&SPAWN_REINFORCEMENTS_CHANCE).set_base_value(1.0);
    }
    // `spawn_mobs` is on (the reinforcement roll needs it) at night on open stone, so boot's ticks can spawn natural
    // zombies: count only what the hit adds. `on_hurt_reinforcements` runs without a tick, so nothing else spawns between.
    let before = srv.eids_of("minecraft:zombie");
    assert!(before.contains(&zombie_eid), "the summoned zombie is alive before the hit");

    zombie::on_hurt_reinforcements(&mut srv.server, zombie_eid, Some(player));

    let added: Vec<i32> = srv.eids_of("minecraft:zombie").into_iter().filter(|e| !before.contains(e)).collect();
    assert_eq!(added.len(), 1, "one reinforcement is summoned");
    let callee = added[0];

    let at = srv.server.entity_of(callee).expect("callee").pos;
    assert!(
        at.x.fract() == 0.0 && at.z.fract() == 0.0,
        "Zombie setPos(xt, yt, zt) puts the zombie on the block corner in x and z, got {at:?}"
    );
    let player_pos = srv.player(N).pos;
    let dist = ((at.x - player_pos.x).powi(2) + (at.y - player_pos.y).powi(2) + (at.z - player_pos.z).powi(2)).sqrt();
    assert!(dist >= 7.0, "hasNearbyAlivePlayer(7.0) refuses a spot within 7 blocks, got {dist}");

    let caller = chance_of(&srv, zombie_eid).expect("caller");
    assert!((caller - 0.95).abs() < 1e-6, "the caller pays -0.05 on its chance (1.0 -> 0.95), got {caller}");

    let EntData::Mob(mob) = &srv.server.entity_of(callee).expect("callee").data else { panic!("a mob") };
    let target = mob.ai.state.target.map(|t| t.id);
    assert_eq!(target, Some(player), "the reinforcement targets the player that was hit");
    let callee_mods: Vec<f64> = mob
        .living
        .attributes
        .instances()
        .iter()
        .filter(|i| i.def.name == "minecraft:spawn_reinforcements")
        .flat_map(|i| i.permanent_modifiers().filter(|m| m.id == "minecraft:reinforcement_callee_charge").map(|m| m.amount))
        .collect();
    assert_eq!(callee_mods.len(), 1, "the callee carries its -0.05 charge");
    assert!((callee_mods[0] + 0.05).abs() < 1e-6, "the callee charge is -0.05, got {}", callee_mods[0]);
}

/// The leader roll (`Zombie`): `difficultyModifier * 0.05F` on HARD, then a reinforcement chance bonus of
/// `U(0.5, 0.75)`, a max-health multiplier of `1 + U(1, 4)`, and a full heal. Each leader is at full health.
#[test]
fn leader_zombies_get_the_reinforcement_and_health_bonus_and_spawn_at_full_health() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(-30, 201, -30);
    let mut leaders = 0;
    for i in 0..300 {
        let eid = srv.summon_plain("minecraft:zombie", -30.5 + (i % 10) as f64, 201.0, -30.5 + (i / 10) as f64);
        let difficulty = beichen_server::gameplay::spawning::difficulty_instance(&srv.server, beichen_server::level::LevelId::OVERWORLD, pos);
        beichen_server::gameplay::spawning::finalize_spawn(&mut srv.server, eid, &difficulty, None);
        let chance = chance_of(&srv, eid).expect("zombie");
        if chance < 0.5 {
            continue;
        }
        leaders += 1;
        let e = srv.server.entity_of(eid).expect("zombie");
        let EntData::Mob(mob) = &e.data else { panic!("a mob") };
        let max = mob.living.attributes.value_now("max_health");
        assert!(max >= 20.0 * 2.0, "the leader max health multiplier is at least 1 + 1 (got {max})");
        assert!(
            (mob.living.health as f64 - max).abs() < 1e-3,
            "a leader spawns at full health (health {} of {max})",
            mob.living.health
        );
    }
    assert!(leaders > 0, "300 HARD zombies at 5% each produce leaders (got {leaders})");
}

/// `Mob.finalizeSpawn` records the follow-range bonus as an ADD_MULTIPLIED_BASE modifier with id `random_spawn_bonus`
/// (`Mob`), and the follow-range state follows the attribute. A leader zombie records its chance bonus
/// (ADD_VALUE, U(0.5, 0.75)) and its max-health bonus (ADD_MULTIPLIED_TOTAL, U(1, 4)) as `leader_zombie_bonus` modifiers
/// (`Zombie`), and its base chance is the randomized `[0, 0.1)` (`Zombie`). Folding the bonuses
/// into base values would lose them on the next attribute recalculation.
#[test]
fn zombie_bonuses_are_vanilla_attribute_modifiers() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(-30, 201, -30);
    let mut leaders = 0;
    for i in 0..300 {
        let eid = srv.summon_plain("minecraft:zombie", -30.5 + (i % 10) as f64, 201.0, -30.5 + (i / 10) as f64);
        let difficulty = difficulty_instance(&srv.server, LevelId::OVERWORLD, pos);
        finalize_spawn(&mut srv.server, eid, &difficulty, None);
        let EntData::Mob(mob) = &srv.server.entity_of(eid).expect("zombie").data else { panic!("a mob") };
        let instance = |name: &str| {
            mob.living
                .attributes
                .instances()
                .iter()
                .find(|i| i.def.name == name)
                .unwrap_or_else(|| panic!("no {name}"))
        };
        let follow = instance("minecraft:follow_range");
        let follow_bonus = follow
            .permanent_modifiers()
            .find(|m| m.id == "minecraft:random_spawn_bonus")
            .unwrap_or_else(|| panic!("the follow range carries random_spawn_bonus"));
        assert!(matches!(follow_bonus.operation, ModifierOp::AddMultipliedBase), "Mob is ADD_MULTIPLIED_BASE");
        assert_eq!(
            mob.ai.state.follow_range.to_bits(),
            mob.living.attributes.value_now("follow_range").to_bits(),
            "the follow-range state is the attribute's value"
        );

        let reinforcements = instance("minecraft:spawn_reinforcements");
        assert!(
            (0.0..0.10000000149011612).contains(&reinforcements.base_value()),
            "the base chance is nextDouble * 0.1 (Zombie), got {}",
            reinforcements.base_value()
        );
        let Some(chance) = reinforcements.permanent_modifiers().find(|m| m.id == "minecraft:leader_zombie_bonus") else {
            continue;
        };
        leaders += 1;
        assert!(matches!(chance.operation, ModifierOp::AddValue), "Zombie is ADD_VALUE");
        assert!((0.5..0.75).contains(&chance.amount), "the leader chance bonus is U(0.5, 0.75), got {}", chance.amount);
        let health = instance("minecraft:max_health")
            .permanent_modifiers()
            .find(|m| m.id == "minecraft:leader_zombie_bonus")
            .unwrap_or_else(|| panic!("a leader carries its max-health bonus"));
        assert!(matches!(health.operation, ModifierOp::AddMultipliedTotal), "Zombie is ADD_MULTIPLIED_TOTAL");
        assert!((1.0..4.0).contains(&health.amount), "the leader health bonus is U(1, 4), got {}", health.amount);
    }
    assert!(leaders > 0, "300 HARD zombies at 5% each produce leaders (got {leaders})");
}

/// `Zombie.hurtServer` reads `this.getTarget()` (`Zombie`), which is `asValidTarget(target)` (`Mob`).
/// A stored target that went creative (or died) is no target, so a hit with no entity source summons nothing aimed at it.
fn invalid_stored_target_summons_no_reinforcement(make_invalid: impl FnOnce(&mut TestServer)) {
    let (mut srv, _c) = boot();
    let player = srv.eid(N);
    let zombie_eid = srv.summon_plain("minecraft:zombie", 20.5, 201.0, 0.5);
    if let Some(EntData::Mob(mob)) = srv.server.entity_of_mut(zombie_eid).map(|e| &mut e.data) {
        mob.living.attributes.ensure(&SPAWN_REINFORCEMENTS_CHANCE).set_base_value(1.0);
    }
    mobs::set_mob_target(&mut srv.server, zombie_eid, Some(player));
    make_invalid(&mut srv);

    let before = srv.eids_of("minecraft:zombie");
    zombie::on_hurt_reinforcements(&mut srv.server, zombie_eid, None);

    let added: Vec<i32> = srv.eids_of("minecraft:zombie").into_iter().filter(|e| !before.contains(e)).collect();
    assert!(added.is_empty(), "no reinforcement while the stored target is invalid, got {added:?}");
}

#[test]
fn creative_stored_target_summons_no_reinforcement() {
    invalid_stored_target_summons_no_reinforcement(|srv| {
        srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    });
}

#[test]
fn dead_stored_target_summons_no_reinforcement() {
    invalid_stored_target_summons_no_reinforcement(|srv| {
        srv.player_mut(N).dead = true;
    });
}
