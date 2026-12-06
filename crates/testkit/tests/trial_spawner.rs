//! M5 trial spawners in-process.
//!
//! - A `/setblock`-placed trial spawner carrying a config with spawn
//!   potentials walks the vanilla state machine
//!   (`TrialSpawnerState.tickAndGetNext`, `TrialSpawnerState`):
//!   INACTIVE → WAITING_FOR_PLAYERS → ACTIVE, spawning its mobs.
//! - Once the config's target total is spawned and every tracked mob died,
//!   the spawner waits out the 40-tick shutter delay, walks the ejection
//!   loop and lands in COOLDOWN (`cooldown_ends_at` = gameTime + 36000).
//! - A spawn egg retargets a trial spawner too
//!   (`TrialSpawnerBlockEntity.setEntityId` → `overrideEntityToSpawn`).

use std::collections::HashSet;

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::trial_spawner::{ConfigRef, TrialSpawnerConfig, TrialSpawnerState};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Decode;

const N: &str = "TrialT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    // `PlayerDetector.NO_CREATIVE_PLAYERS` skips creative players, so the
    // test player stays in survival (mobs are cleared every tick).
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("fill -4 200 -4 4 200 4 minecraft:stone");
    srv.cmd("fill -4 201 -4 4 205 4 minecraft:air");
    (srv, c)
}

fn state_at(srv: &beichen_server::Server, pos: BlockPos) -> TrialSpawnerState {
    let st = srv.overworld().world.block_state(pos);
    beichen_world::blocks::prop(st, "trial_spawner_state")
        .and_then(TrialSpawnerState::from_name)
        .expect("trial_spawner_state property")
}

/// `/setblock` a trial spawner and stamp the zombie config (worldgen pieces
/// do this through the block entity's `normal_config`).
fn place_trial_spawner(srv: &mut TestServer, pos: BlockPos) {
    let out = srv.cmd(&format!(
        "setblock {} {} {} minecraft:trial_spawner",
        pos.x, pos.y, pos.z
    ));
    assert!(!out.contains("rror"), "setblock trial spawner: {out}");
    let level = srv.player(N).level;
    let world = &mut srv.server.level_mut(level).world;
    world.ensure_trial_spawner(pos);
    let ts = world.trial_spawner_mut(pos).expect("registered");
    ts.normal_config = ConfigRef::Table("minecraft:trial_chamber/melee/zombie/normal".into());
    ts.data.next_spawn_data = None;
}

fn zombie_eids(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:zombie")
        .map(|e| e.eid)
        .collect()
}

#[test]
fn trial_spawner_cycles_mobs_and_states() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(0, 201, 0);
    place_trial_spawner(&mut srv, pos);
    assert_eq!(state_at(&srv.server, pos), TrialSpawnerState::Inactive);

    // The world copy spawns its own cave monsters during boot, so "a zombie
    // exists" is true before the spawner has done anything — snapshot the
    // population and wait for the spawner to ADD one. Every later farm step
    // works off the same baseline: only the spawner's mobs count.
    let baseline: HashSet<i32> = zombie_eids(&srv).into_iter().collect();
    let spawned_one = |s: &beichen_server::Server| {
        s.overworld()
            .entities
            .iter()
            .any(|e| !e.removed && e.kind.type_name() == "minecraft:zombie" && !baseline.contains(&e.eid))
    };
    // INACTIVE draws the config's spawn potential and flips to
    // WAITING_FOR_PLAYERS, detection re-arms it and the first mob spawns.
    srv.tick_until("trial spawner spawns a zombie", 200, spawned_one);
    assert_eq!(state_at(&srv.server, pos), TrialSpawnerState::Active);
    assert!(spawned_one(&srv.server));

    // Farm the config to its target total (6 for one player): clear the
    // tracked mobs so the next batch can spawn, until the spawner has
    // finished and every mob is dead → WAITING_FOR_REWARD_EJECTION.
    let mut seen: HashSet<i32> = HashSet::new();
    let mut guard = 0;
    while state_at(&srv.server, pos) != TrialSpawnerState::WaitingForRewardEjection
        && guard < 4000
    {
        for e in srv.server.overworld_mut().entities.iter_mut() {
            if e.kind.type_name() == "minecraft:zombie" && !baseline.contains(&e.eid) {
                seen.insert(e.eid);
                e.removed = true;
            }
        }
        srv.tick_n(1);
        guard += 1;
    }
    assert_eq!(
        state_at(&srv.server, pos),
        TrialSpawnerState::WaitingForRewardEjection,
        "did not finish after {guard} ticks"
    );
    let target = TrialSpawnerConfig::config("minecraft:trial_chamber/melee/zombie/normal")
        .expect("zombie config")
        .calculate_target_total_mobs(0);
    assert!(
        seen.len() as i32 >= target,
        "spawned {} mobs, target {target}",
        seen.len()
    );

    // 40-tick shutter delay → EJECTING_REWARD, whose loop drains the one
    // detected player (no ejecting table in the normal config) → COOLDOWN.
    srv.tick_until("trial spawner reaches cooldown", 600, |s| {
        state_at(s, pos) == TrialSpawnerState::Cooldown
    });
    // The persisted state carries the cooldown deadline
    // (`Packed.MAP_CODEC` → `cooldown_ends_at`).
    let level = srv.player(N).level;
    let be = srv
        .server
        .level(level)
        .world
        .block_entity(pos)
        .expect("trial spawner BE written by the tick");
    assert_eq!(be.get_str("id"), Some("minecraft:trial_spawner"));
    let game_time = srv.server.level(level).world_ticks.game_time();
    let cooldown_ends_at = be.get_long("cooldown_ends_at").unwrap_or(0);
    assert!(
        cooldown_ends_at > game_time,
        "cooldown_ends_at {cooldown_ends_at} must be in the future (now {game_time})"
    );
    assert!(matches!(
        be.get("normal_config"),
        Some(mc_nbt::Tag::String(_))
    ));
}

#[test]
fn spawn_egg_retargets_trial_spawner() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(0, 201, 0);
    place_trial_spawner(&mut srv, pos);
    srv.give(N, "cave_spider_spawn_egg", 1);
    c.hold(&mut srv, "cave_spider_spawn_egg");
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 2);
    let level = srv.player(N).level;
    let world = &srv.server.level(level).world;
    let ts = world.trial_spawner(pos).expect("still registered");
    // `overrideEntityToSpawn`: both configs become inline holders carrying
    // the new entity and the data resets.
    assert!(matches!(ts.normal_config, ConfigRef::Inline(_)));
    assert!(matches!(ts.ominous_config, ConfigRef::Inline(_)));
    assert_eq!(
        ts.normal_config().spawn_potentials[0].data.entity_id(),
        Some("minecraft:cave_spider")
    );
    // The spawner re-draws from the overridden config on the next tick; the
    // drawn data must be the new entity.
    if let Some(sd) = &ts.data.next_spawn_data {
        assert_eq!(sd.entity_id(), Some("minecraft:cave_spider"));
    }
    // `setState(level, INACTIVE)`: the egg's click lands the machine at the
    // top of its cycle; the `place` helper's own tick may already have
    // advanced INACTIVE → WAITING_FOR_PLAYERS → (throttle-gated) ACTIVE, so
    // assert only that none of the deep states survived the reset.
    assert!(
        !matches!(
            state_at(&srv.server, pos),
            TrialSpawnerState::WaitingForRewardEjection
                | TrialSpawnerState::EjectingReward
                | TrialSpawnerState::Cooldown
        ),
        "the egg resets the state machine to the top of its cycle"
    );
    assert!(c.saw::<mc_protocol::packets::play_clientbound_world::BlockEntityData>());
    assert_eq!(c.inv_count("minecraft:cave_spider_spawn_egg"), 0);

    // The retargeted config spawns cave spiders.
    srv.tick_until("cave spiders spawn", 400, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| !e.removed && e.kind.type_name() == "minecraft:cave_spider")
    });
}

/// `TrialSpawner.ejectReward` (`TrialSpawner`): the ejection
/// loop rolls `lootTablesToEject` and spawns every drop as an `ItemEntity`
/// 1.2 blocks above the spawner's bottom centre, firing level event 3014.
#[test]
fn trial_spawner_ejects_reward_loot() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(0, 201, 0);
    place_trial_spawner(&mut srv, pos);
    // The normal config carries no ejection tables; the vanilla ominous one
    // ejects `spawners/ominous/trial_chamber/{key,consumables}`.
    let level = srv.player(N).level;
    {
        // `TrialSpawnerBlockEntity.tickServer(…, isOminous)` reads the
        // `ominous` block-state property each tick, so the test flips it on
        // the block rather than on the BE copy.
        let st = srv.server.level(level).world.block_state(pos);
        let st = beichen_world::blocks::set(st, "ominous", "true");
        srv.server.set_block(level, pos, st, 3);
        let world = &mut srv.server.level_mut(level).world;
        let ts = world.trial_spawner_mut(pos).expect("registered");
        ts.ominous_config =
            ConfigRef::Table("minecraft:trial_chamber/melee/zombie/ominous".into());
    }
    // Drive the machine to EJECTING_REWARD: farm the config to its target
    // total, then let the 40-tick shutter delay run.
    let mut guard = 0;
    while state_at(&srv.server, pos) != TrialSpawnerState::WaitingForRewardEjection
        && guard < 4000
    {
        for e in srv.server.overworld_mut().entities.iter_mut() {
            if e.kind.type_name() == "minecraft:zombie" {
                e.removed = true;
            }
        }
        srv.tick_n(1);
        guard += 1;
    }
    assert_eq!(
        state_at(&srv.server, pos),
        TrialSpawnerState::WaitingForRewardEjection,
        "did not finish after {guard} ticks"
    );
    let before = srv.item_entities().len();
    let count_items = |s: &beichen_server::Server| {
        s.overworld()
            .entities
            .iter()
            .filter(|e| {
                e.kind == beichen_player::entity::store::EntityKind::Item
            })
            .count()
    };
    srv.tick_until("trial spawner ejects a reward", 200, |s| {
        count_items(s) > before
    });
    let drops = srv.item_entities();
    assert!(drops.len() > before, "ejectReward spawned no item entity");
    // `DefaultDispenseItemBehavior.spawnItem` places the whole drop column
    // 1.2 above the block's bottom centre.
    for (eid, at) in &drops[before..] {
        assert!(
            (at.x - 0.5).abs() < 0.5 && (at.z - 0.5).abs() < 0.5,
            "drop {eid} at {at:?} must sit over the spawner"
        );
    }
    c.sync(&mut srv, 3);
    assert!(
        c.all::<mc_protocol::packets::play_clientbound_world::LevelEvent>()
            .iter()
            .any(|e| e.event_type == 3014),
        "level event 3014 (trial spawner eject)"
    );
    // The ejected stacks come from the ominous tables.
    let ejected: Vec<String> = drops[before..]
        .iter()
        .filter_map(|(eid, _)| {
            srv.server.overworld().entities.iter().find(|e| e.eid == *eid)
        })
        .filter_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Item { stack, .. } => {
                Some(stack.item.name().to_string())
            }
            _ => None,
        })
        .collect();
    assert!(!ejected.is_empty(), "ejected items must be readable");
    // The ominous zombie config's two tables
    // (`spawners/ominous/trial_chamber/{key,consumables}.json`) hold exactly
    // these items, so an ejection must not produce anything else.
    for name in &ejected {
        assert!(
            matches!(
                name.as_str(),
                "minecraft:ominous_trial_key"
                    | "minecraft:cooked_chicken"
                    | "minecraft:cooked_beef"
                    | "minecraft:bread"
                    | "minecraft:baked_potato"
                    | "minecraft:golden_carrot"
                    | "minecraft:arrow"
                    | "minecraft:fire_charge"
                    | "minecraft:wind_charge"
                    | "minecraft:potion"
                    | "minecraft:lingering_potion"
                    | "minecraft:splash_potion"
            ),
            "unexpected ejection drop {name}"
        );
    }
}

/// `PlayerDetector.NO_CREATIVE_PLAYERS` tests `blockPosition().closerThan(pos, range)`
/// (`PlayerDetector`), and `closerThan` is `distSqr < Mth.square(distance)`
/// (`Vec3i`): a sphere. A survival player at block (13, 201, 13) is 18.4
/// blocks from a 14-block spawner, outside the sphere, though inside its cube. The
/// control at (9, 201, 9) is 12.7 blocks away and must start the spawner.
#[test]
fn trial_detection_is_a_sphere_not_a_cube() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(0, 201, 0);
    place_trial_spawner(&mut srv, pos);

    srv.tp(N, 13.5, 201.0, 13.5);
    srv.tick_n(200);
    assert_eq!(
        state_at(&srv.server, pos),
        TrialSpawnerState::WaitingForPlayers,
        "a player at the cube corner (18.4 blocks) must not be detected"
    );

    srv.tp(N, 9.5, 201.0, 9.5);
    srv.tick_until("a player inside the sphere starts the spawner", 200, |s| {
        state_at(s, pos) == TrialSpawnerState::Active
    });
}

#[test]
fn a_visible_player_detected_with_a_vanished_player_keeps_the_trial_effect_public() {
    let (mut srv, _hidden) = boot();
    let mut watcher = FakeClient::connect(&mut srv, "TrialWatcher");
    srv.tp("TrialWatcher", 16.5, 201.0, 0.5);
    let _visible = FakeClient::connect(&mut srv, "TrialVisible");
    srv.tp(N, 0.5, 201.0, 2.5);
    srv.tp("TrialVisible", 2.5, 201.0, 0.5);
    srv.player_mut("TrialVisible").gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(N);
    let uuid = srv.player(N).identity.uuid;
    srv.server.set_hidden_by_default(uuid, true);
    srv.player_mut("TrialWatcher").hidden_entities.insert(eid);

    let pos = BlockPos::new(0, 201, 0);
    place_trial_spawner(&mut srv, pos);
    watcher.until(&mut srv, "joint detection effect", 100, |c| {
        c.all::<wp::LevelEvent>().iter().any(|e| e.pos == pos && e.event_type == 3013 && e.data == 2)
    });
}

/// `/effect give` a bad omen on the test player.
fn give_bad_omen(srv: &mut TestServer, amplifier: i32) {
    let out = srv.cmd(&format!("effect give {N} minecraft:bad_omen 1000 {amplifier}"));
    assert!(!out.contains("rror"), "effect give bad_omen: {out}");
}

fn ominous_flag(srv: &beichen_server::Server, pos: BlockPos) -> bool {
    let st = srv.overworld().world.block_state(pos);
    beichen_world::blocks::prop(st, "ominous") == Some("true")
}

/// Point the spawner at the ominous zombie config (worldgen stamps both configs).
fn stamp_ominous_config(srv: &mut TestServer, pos: BlockPos) {
    let level = srv.player(N).level;
    let ts = srv
        .server
        .level_mut(level)
        .world
        .trial_spawner_mut(pos)
        .expect("registered");
    ts.ominous_config = ConfigRef::Table("minecraft:trial_chamber/melee/zombie/ominous".into());
}

/// `TrialSpawnerStateData.tryDetectPlayers` (`TrialSpawnerStateData`) with a bad
/// omen in sight: `applyOminous` sets the block flag, and `transformBadOmenIntoTrialOmen`
///  trades the bad omen (amplifier 1) for a trial omen one level up that lasts
/// 18000 ticks per level: 18000 * (1 + 1) = 36000, minus the few ticks since.
#[test]
fn bad_omen_in_sight_turns_the_spawner_ominous() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(0, 201, 0);
    place_trial_spawner(&mut srv, pos);
    give_bad_omen(&mut srv, 1);
    srv.tick_until("a bad omen in sight turns the spawner ominous", 400, |s| {
        ominous_flag(s, pos)
    });

    let player = srv.player(N);
    assert!(
        player
            .effects
            .values()
            .all(|e| e.effect_data().name != "minecraft:bad_omen"),
        "the bad omen is consumed"
    );
    let trial = player
        .effects
        .values()
        .find(|e| e.effect_data().name == "minecraft:trial_omen")
        .expect("a trial omen replaces the bad omen");
    assert_eq!(trial.amplifier, 0);
    assert!(
        (35_000..=36_000).contains(&trial.duration),
        "trial omen duration {}",
        trial.duration
    );
}

/// `TrialSpawnerState.spawnOminousOminousItemSpawner` (`TrialSpawnerState`): an
/// ominous spawner with a player in range drops its dispensing item as an
/// `ominous_item_spawner` entity.
#[test]
fn ominous_spawner_showers_items_above_the_player() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(0, 201, 0);
    place_trial_spawner(&mut srv, pos);
    stamp_ominous_config(&mut srv, pos);
    give_bad_omen(&mut srv, 0);
    srv.tick_until("the spawner turns ominous", 400, |s| ominous_flag(s, pos));
    // The ominous zombies attack the test player, and a dead player is no target for the
    // shower (`PlayerDetector`/`nearbyPlayers` filter on `isAlive`), so keep it at full
    // health while the shower runs.
    let mut showered = false;
    for _ in 0..1200 {
        srv.player_mut(N).health = 20.0;
        srv.tick_n(1);
        showered = srv.server.overworld().entities.iter().any(|e| {
            !e.removed && e.kind.type_name() == "minecraft:ominous_item_spawner"
        });
        if showered {
            break;
        }
    }
    assert!(showered, "an ominous item spawner appears above the player");
}

/// `TrialSpawner.removeOminous` (`TrialSpawner`) runs when the cooldown ends
/// (`TrialSpawnerState`): the flag clears and the spawner returns to
/// WAITING_FOR_PLAYERS.
#[test]
fn ominous_flag_clears_when_the_cooldown_ends() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(0, 201, 0);
    place_trial_spawner(&mut srv, pos);
    give_bad_omen(&mut srv, 0);
    srv.tick_until("the spawner turns ominous", 400, |s| ominous_flag(s, pos));

    // Put the spawner into COOLDOWN with its deadline passed and nobody detected.
    let level = srv.player(N).level;
    let st = srv.server.overworld().world.block_state(pos);
    let st = beichen_world::blocks::set(st, "trial_spawner_state", "cooldown");
    srv.server
        .set_block(level, pos, st, beichen_world::update::flags::UPDATE_ALL);
    {
        let ts = srv
            .server
            .level_mut(level)
            .world
            .trial_spawner_mut(pos)
            .expect("registered");
        ts.data.detected_players.clear();
        ts.data.cooldown_ends_at = 0;
    }
    srv.tick_until("the cooldown ends and the ominous flag clears", 200, |s| {
        !ominous_flag(s, pos) && state_at(s, pos) == TrialSpawnerState::WaitingForPlayers
    });
}

/// The placement and the spawner's first state change are two `block_update`s, not one. Vanilla
/// broadcasts the queued change at the start of the next tick (`ServerLevel.tick` →
/// `chunkSource.tick`, `ServerLevel` → `ServerChunkCache.broadcastChangedChunks`,
/// `ServerChunkCache`), before `runBlockEvents` and the block entities. The
/// INACTIVE → WAITING_FOR_PLAYERS write the block entity makes in that tick is queued after it, and
/// goes out in the following tick. Before the flush moved after the random ticks, both writes
/// coalesced into one update carrying only the final state; the oracle sends both
/// (`packet_diff.js trial-omen`: oracle `block_change` 35513 then 35514, ours 35514 alone).
#[test]
fn placement_and_first_spawner_state_change_are_separate_block_updates() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(0, 201, 0);
    c.clear_journal();
    place_trial_spawner(&mut srv, pos);
    c.sync(&mut srv, 2);
    let mut states = Vec::new();
    for (id, body) in c.packets() {
        if id != wp::BlockUpdate::ID {
            continue;
        }
        let r = &mut &body[..];
        let upd = <wp::BlockUpdate>::decode(r).expect("block_update");
        if upd.pos == pos {
            states.push(upd.state.0);
        }
    }
    assert_eq!(
        states.len(),
        2,
        "placement and the WAITING_FOR_PLAYERS write are two block updates: {states:?}"
    );
    let placed = mc_data::block::BlockState(states[0]);
    let waiting = mc_data::block::BlockState(states[1]);
    assert_eq!(beichen_world::blocks::prop(placed, "trial_spawner_state"), Some("inactive"));
    assert_eq!(beichen_world::blocks::prop(waiting, "trial_spawner_state"), Some("waiting_for_players"));
}
