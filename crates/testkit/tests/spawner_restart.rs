//! The two spawner families the 2026-11-08/11-14 playtests reported as dead
//! (`docs/playtest-2026-11-08.md` row 73 trial spawners, `-11-14.md` row 20
//! mob spawners), measured on the path production actually takes: a block
//! entity that comes back from a **saved chunk** and then ticks.
//!
//! A chunk's block entities are registered into the per-level ticking lists
//! only when the chunk is promoted to ticking (`World::promote_subject` →
//! `register_spawners_in_chunk` / `register_trial_spawners_in_chunk`), so a
//! spawner that is `setblock`-placed and ticked in the same session (which
//! `spawners.rs` / `trial_spawner.rs` already cover) proves nothing about the
//! world a player reloads into. Both tests write the BE, `save_all`, drop the
//! server, boot a second server over the same directory and require a mob.
//!
//! Vanilla anchors:
//! - `BaseSpawner.load`/`serverTick` (`BaseSpawner`): the
//!   saved `Delay`/`SpawnData` drive the countdown, `isNearPlayer` needs a
//!   non-spectator player within `RequiredPlayerRange` (16), and every cycle
//!   ends in `delay()` + `broadcastEvent`.
//! - `TrialSpawner.load` (`TrialSpawner`): `normal_config` /
//!   `ominous_config` are `Holder<TrialSpawnerConfig>` ids — the trial
//!   chamber templates store registry keys such as
//!   `minecraft:trial_chamber/breeze/normal` (dumped from
//!   `assets/structure/trial_chambers/spawner/breeze/breeze.nbt`), and
//!   `TrialSpawnerState.tickAndGetNext` (`TrialSpawnerState`)
//!   walks INACTIVE → WAITING_FOR_PLAYERS → ACTIVE once a player is detected
//!   (`TrialSpawnerStateData.tryDetectPlayers`), spawning up to
//!   the config's target (`calculateTargetTotalMobs`, 2 for the breeze cell).

use std::path::{Path, PathBuf};

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use mc_nbt::Compound;

const SPAWNER: BlockPos = BlockPos::new(0, 201, 0);
const TRIAL: BlockPos = BlockPos::new(0, 201, 0);

/// A dir under the system temp dir, removed on drop (the restart tests share
/// one directory between two server lifetimes).
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-spawner-restart-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        TempDir(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn block(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

/// The worldgen shape: `SpawnerBlockEntity` NBT with the registry ids the
/// trial chamber templates carry.
fn trial_spawner_nbt(pos: BlockPos, normal: &str, ominous: &str) -> Compound {
    let mut nbt = Compound::new();
    nbt.put_str("id", "minecraft:trial_spawner");
    nbt.put_int("x", pos.x);
    nbt.put_int("y", pos.y);
    nbt.put_int("z", pos.z);
    nbt.put_str("normal_config", normal);
    nbt.put_str("ominous_config", ominous);
    nbt
}

#[test]
fn mob_spawner_from_a_saved_chunk_still_spawns() {
    let dir = TempDir::new("spawner");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot 1");
        srv.setup_platform();
        // Night: `Monster.getWalkTargetValue` (`-getPathfindingCostFromLightLevels`)
        // needs `maxLocalRawBrightness <= 12` (`Monster`), the same
        // gate `spawners.rs` sets up for its blaze.
        srv.cmd("time set 18000");
        let world = &mut srv.server.overworld_mut().world;
        world.set_block(SPAWNER, block("minecraft:spawner"));
        world.ensure_spawner(SPAWNER);
        let mut random = srv.server.overworld().world_ticks.random;
        let spawner = srv
            .server
            .overworld_mut()
            .world
            .spawner_mut(SPAWNER)
            .expect("spawner registered on the block write");
        // `SpawnEggItem.useOn` → `BaseSpawner.setEntityId` retargets the
        // spawner to a blaze, then a near-zero delay makes the first cycle
        // fire within the second session's budget.
        spawner.set_entity_id("minecraft:blaze", &mut random);
        spawner.spawn_delay = 1;
        srv.server.overworld_mut().world_ticks.random = random;
        // The shutdown save writes every per-level block-entity list into its
        // chunk (`World::persist_block_entities`).
        srv.server.save_all();
    }
    let mut srv = TestServer::over_world(dir.path()).expect("boot 2");
    srv.cmd("time set 18000");
    let mut client = FakeClient::connect(&mut srv, "SpawnProbe");
    srv.tp("SpawnProbe", 2.5, 201.0, 0.5);
    srv.player_mut("SpawnProbe").gamemode = beichen_player::GAMEMODE_SURVIVAL;
    client.sync(&mut srv, 4);
    srv.ensure_chunks(SPAWNER, 1);
    assert!(
        srv.server.overworld().world.spawner(SPAWNER).is_some(),
        "the spawner BE is registered after the reload"
    );
    let mut blazes = 0;
    for _ in 0..900 {
        srv.tick();
        blazes = srv.eids_of("minecraft:blaze").len();
        if blazes > 0 {
            break;
        }
    }
    assert!(
        blazes > 0,
        "the reloaded spawner never produced a blaze\n{}",
        srv.mob_census(mc_data::math::Vec3::new(0.5, 201.0, 0.5), 32.0)
    );
}

#[test]
fn trial_spawner_from_worldgen_nbt_activates_after_restart() {
    let dir = TempDir::new("trial");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot 1");
        srv.setup_platform();
        srv.cmd("time set 18000");
        let world = &mut srv.server.overworld_mut().world;
        world.set_block(TRIAL, block("minecraft:trial_spawner"));
        world.set_block_entity(
            TRIAL,
            trial_spawner_nbt(
                TRIAL,
                "minecraft:trial_chamber/breeze/normal",
                "minecraft:trial_chamber/breeze/ominous",
            ),
        );
        world.ensure_trial_spawner(TRIAL);
        let cfg = world.trial_spawner(TRIAL).expect("trial spawner").active_config();
        assert_eq!(
            cfg.spawn_potentials.len(),
            1,
            "the breeze cell's registry config resolves to one spawn potential"
        );
        assert_eq!(cfg.spawn_potentials[0].data.entity_id(), Some("minecraft:breeze"));
        srv.server.save_all();
    }
    let mut srv = TestServer::over_world(dir.path()).expect("boot 2");
    srv.cmd("time set 18000");
    let mut client = FakeClient::connect(&mut srv, "TrialProbe");
    // The spawner centres its scan on the block, so stand three blocks away
    // with a clear sight line (the platform is air above y=200).
    srv.tp("TrialProbe", 3.5, 201.0, 0.5);
    srv.player_mut("TrialProbe").gamemode = beichen_player::GAMEMODE_SURVIVAL;
    client.sync(&mut srv, 4);
    srv.ensure_chunks(TRIAL, 1);
    assert!(
        srv.server.overworld().world.trial_spawner(TRIAL).is_some(),
        "the trial spawner BE is registered after the reload"
    );
    let mut breezes = 0;
    let mut state = String::new();
    for _ in 0..400 {
        srv.tick();
        state = beichen_world::blocks::prop(
            srv.server.overworld().world.block_state(TRIAL),
            "trial_spawner_state",
        )
        .unwrap_or("?")
        .to_string();
        breezes = srv.eids_of("minecraft:breeze").len();
        if breezes > 0 {
            break;
        }
    }
    let data = &srv
        .server
        .overworld()
        .world
        .trial_spawner(TRIAL)
        .expect("trial spawner")
        .data;
    assert!(
        breezes > 0,
        "the reloaded trial spawner never activated (state {state}, \
         detected {:?}, total spawned {})",
        data.detected_players, data.total_mobs_spawned
    );
}
