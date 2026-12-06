//! `CarvedPumpkinBlock` — the snow/iron/copper golem patterns
//! (`CarvedPumpkinBlock`).
//!
//! `onPlace` calls [`try_spawn_golem`] whenever a carved pumpkin
//! or jack o'lantern lands on a cell that did not already hold the same
//! block. The three patterns are searched in vanilla order (snow, iron,
//! copper) with the shared [`BlockPattern`](crate::block_pattern::BlockPattern)
//! matcher (`BlockPattern.find`, `BlockPattern`); the first match
//! that creates a mob wins, the others are not tried.
//!
//! Spawn (`CarvedPumpkinBlock.spawnGolemInWorld`): clear the
//! pattern cells with the 2001 destroy level event, spawn the golem at the
//! cell the pattern names +0.5/+0.05/+0.5, fire `SUMMONED_ENTITY` for every
//! player whose hitbox intersects the golem's box inflated by 5, then pulse
//! the cleared cells' neighbours. The copper variant additionally reads the
//! weathering stage from the copper cell's cached state, converts that cell
//! into a copper chest (`replaceCopperBlockWithChest`) and calls
//! `CopperGolem.spawn(weatherState)` (`CopperGolem`).

use crate::host::WorldOps as _;
use std::sync::{Arc, LazyLock};

use beichen_world::blocks::{dir, misc};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use crate::advancements;
use crate::block_pattern::{BlockPattern, BlockPatternBuilder, BlockPatternMatch};
use beichen_state::level::LevelId;
use beichen_state::misc_state::SoundSource;

/// `PUMPKINS_PREDICATE` (`CarvedPumpkinBlock`).
fn is_pumpkin(state: BlockState) -> bool {
    matches!(
        state.block().name(),
        "minecraft:carved_pumpkin" | "minecraft:jack_o_lantern"
    )
}

/// `getOrCreateSnowGolemFull` (`CarvedPumpkinBlock`).
static SNOW_PATTERN: LazyLock<BlockPattern> = LazyLock::new(|| {
    BlockPatternBuilder::start()
        .aisle(&["^", "#", "#"])
        .where_char('^', Arc::new(is_pumpkin))
        .where_char(
            '#',
            Arc::new(|s: BlockState| s.block().name() == "minecraft:snow_block"),
        )
        .build()
});

fn snow_pattern() -> &'static BlockPattern {
    &SNOW_PATTERN
}

/// `getOrCreateIronGolemFull` (`CarvedPumpkinBlock`).
static IRON_PATTERN: LazyLock<BlockPattern> = LazyLock::new(|| {
    BlockPatternBuilder::start()
        .aisle(&["~^~", "###", "~#~"])
        .where_char('^', Arc::new(is_pumpkin))
        .where_char(
            '#',
            Arc::new(|s: BlockState| s.block().name() == "minecraft:iron_block"),
        )
        .where_char('~', Arc::new(|s: BlockState| s.is_air()))
        .build()
});

fn iron_pattern() -> &'static BlockPattern {
    &IRON_PATTERN
}

/// `getOrCreateCopperGolemFull` (`CarvedPumpkinBlock`).
static COPPER_PATTERN: LazyLock<BlockPattern> = LazyLock::new(|| {
    BlockPatternBuilder::start()
        .aisle(&["^", "#"])
        .where_char('^', Arc::new(is_pumpkin))
        .where_char(
            '#',
            Arc::new(|s: BlockState| s.is_in_tag("minecraft:copper")),
        )
        .build()
});

fn copper_pattern() -> &'static BlockPattern {
    &COPPER_PATTERN
}

/// `CarvedPumpkinBlock.getOrCreateSnowGolemBase` (`CarvedPumpkinBlock`): `" " / "#" / "#"` with snow.
static SNOW_BASE: LazyLock<BlockPattern> = LazyLock::new(|| {
    BlockPatternBuilder::start()
        .aisle(&[" ", "#", "#"])
        .where_char('#', Arc::new(|s: BlockState| s.block().name() == "minecraft:snow_block"))
        .build()
});

/// `getOrCreateIronGolemBase` (`CarvedPumpkinBlock`): `"~ ~" / "###" / "~#~"` with iron.
static IRON_BASE: LazyLock<BlockPattern> = LazyLock::new(|| {
    BlockPatternBuilder::start()
        .aisle(&["~ ~", "###", "~#~"])
        .where_char('#', Arc::new(|s: BlockState| s.block().name() == "minecraft:iron_block"))
        .where_char('~', Arc::new(|s: BlockState| s.is_air()))
        .build()
});

/// `getOrCreateCopperGolemBase` (`CarvedPumpkinBlock`): `" " / "#"` with copper.
static COPPER_BASE: LazyLock<BlockPattern> = LazyLock::new(|| {
    BlockPatternBuilder::start()
        .aisle(&[" ", "#"])
        .where_char('#', Arc::new(|s: BlockState| s.is_in_tag("minecraft:copper")))
        .build()
});

/// `CarvedPumpkinBlock.canSpawnGolem(level, topPos)` (`CarvedPumpkinBlock`): one of the three golem bases
/// stands under `top_pos`, so a pumpkin placed there would complete a golem. The dispenser asks this before placing.
pub fn can_spawn_golem(server: &beichen_state::ServerState, level: LevelId, top: BlockPos) -> bool {
    SNOW_BASE.find(server, level, top).is_some()
        || IRON_BASE.find(server, level, top).is_some()
        || COPPER_BASE.find(server, level, top).is_some()
}

/// `CarvedPumpkinBlock.onPlace` → `trySpawnGolem` (`CarvedPumpkinBlock:
/// 53-57,65-107`). Called after a carved pumpkin / jack o'lantern placement
/// (see the hook in `gameplay::blocks::place_block_item`).
pub fn try_spawn_golem(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    if let Some(m) = snow_pattern().find(server, level, pos) {
        let (cell, _) = m.get_block(0, 2, 0);
        if spawn_golem_in_world(server, level, &m, "minecraft:snow_golem", cell, |_| {}).is_some()
        {
            return;
        }
    }
    if let Some(m) = iron_pattern().find(server, level, pos) {
        let (cell, _) = m.get_block(1, 2, 0);
        let spawned = spawn_golem_in_world(server, level, &m, "minecraft:iron_golem", cell, |mob| {
            // `IronGolem.setPlayerCreated(true)` (`IronGolem`).
            if let MobVariant::IronGolem { player_created, .. } = &mut mob.variant {
                *player_created = true;
            }
        });
        if spawned.is_some() {
            return;
        }
    }
    if let Some(m) = copper_pattern().find(server, level, pos) {
        // `getWeatherStateFromPattern` (`CarvedPumpkinBlock`)
        // reads the copper cell's *cached* state (before the clear).
        let weather = weather_state(m.get_block(0, 1, 0).1);
        let (cell, _) = m.get_block(0, 0, 0);
        if let Some(eid) = spawn_golem_in_world(server, level, &m, "minecraft:copper_golem", cell, |_| {}) {
            // `replaceCopperBlockWithChest` then
            // `copperGolem.spawn(weatherState)`.
            replace_copper_block_with_chest(server, level, &m);
            set_copper_golem_weather(server, eid, weather);
        }
    }
}

/// `CarvedPumpkinBlock.spawnGolemInWorld` (`CarvedPumpkinBlock`):
/// create the mob, clear the pattern, add it, fire `SUMMONED_ENTITY` for the
/// players within 5 blocks of its box, then update the pattern blocks.
fn spawn_golem_in_world(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    m: &BlockPatternMatch,
    name: &str,
    spawn_cell: BlockPos,
    configure: impl FnOnce(&mut MobData),
) -> Option<i32> {
    // `golem.snapTo(spawnPos.getX() + 0.5, spawnPos.getY() + 0.05,
    // spawnPos.getZ() + 0.5, 0.0F, 0.0F)`.
    let feet = Vec3::new(
        spawn_cell.x as f64 + 0.5,
        spawn_cell.y as f64 + 0.05,
        spawn_cell.z as f64 + 0.5,
    );
    // `EntityTypes.X.create(level, EntitySpawnReason.TRIGGERED)` — no
    // `finalizeSpawn`. A failed create leaves the pattern untouched.
    let mut mob = server.create_mob_for_spawn(level, name, feet, "natural")?;
    configure(&mut mob);
    clear_pattern_blocks(server, level, m);
    let eid = server.add_mob_at(level, mob, feet, 0.0, 0.0);
    // `level.getEntitiesOfClass(ServerPlayer.class, golem.getBoundingBox()
    // .inflate(5.0))`.
    if advancements::listening_any(server, mc_advancements::TriggerKind::SummonedEntity) {
        for pid in server.players_near_entity(eid, 5.0) {
            advancements::summoned_entity(server, pid, eid);
        }
    }
    update_pattern_blocks(server, level, m);
    Some(eid)
}

/// `CarvedPumpkinBlock.clearPatternBlocks` (`CarvedPumpkinBlock`):
/// every `[right, down, 0]` cell becomes air (flag 2) and emits the 2001
/// destroy level event with the old state id.
pub fn clear_pattern_blocks(server: &mut beichen_state::ServerState, level: LevelId, m: &BlockPatternMatch) {
    for right in 0..m.width() {
        for down in 0..m.height() {
            let (pos, old) = m.get_block(right, down, 0);
            server.set_block(level, pos, BlockState::AIR, beichen_world::update::flags::UPDATE_CLIENTS);
            // `level.levelEvent(2001, pos, Block.getId(state))`.
            server.broadcast_level_event_at(level, 2001, pos, old.0 as i32);
        }
    }
}

/// `CarvedPumpkinBlock.updatePatternBlocks` (`CarvedPumpkinBlock`):
/// `level.updateNeighborsAt(pos, Blocks.AIR)` for every cleared cell.
pub fn update_pattern_blocks(server: &mut beichen_state::ServerState, level: LevelId, m: &BlockPatternMatch) {
    for right in 0..m.width() {
        for down in 0..m.height() {
            let (pos, _) = m.get_block(right, down, 0);
            server.update_neighbours_on_block_set(level, pos, BlockState::AIR);
        }
    }
}

/// `CarvedPumpkinBlock.replaceCopperBlockWithChest` (`CarvedPumpkinBlock:
/// 109-114`): the copper cell's cached state picks the copper chest block
/// and waxedness; the pumpkin's `facing` becomes the chest facing.
fn replace_copper_block_with_chest(server: &mut beichen_state::ServerState, level: LevelId, m: &BlockPatternMatch) {
    let (copper_pos, copper_state) = m.get_block(0, 1, 0);
    let (_, pumpkin_state) = m.get_block(0, 0, 0);
    let facing = pumpkin_state
        .property("facing")
        .and_then(dir::from_name)
        .unwrap_or(dir::NORTH);
    let chest = {
        let mut ctx = server.level_ctx(level);
        misc::copper_chest_from_copper_block(&mut ctx, copper_state.block(), facing, copper_pos)
    };
    server.set_block(level, copper_pos, chest, beichen_world::update::flags::UPDATE_CLIENTS);
}

/// `CarvedPumpkinBlock.getWeatherStateFromPattern` (`CarvedPumpkinBlock:
/// 95-105`): the copper cell's `WeatheringCopper.WeatherState` ordinal. A
/// waxed block takes its unwaxed twin's stage (`HoneycombItem.WAX_OFF_BY_BLOCK`,
/// ); anything else is `UNAFFECTED` (0).
fn weather_state(state: BlockState) -> u8 {
    let name = state.block().name();
    if let Some(stage) = misc::weathering_stage_of(name) {
        return stage;
    }
    if let Some((unwaxed, _)) = misc::WAXABLES.iter().find(|(_, waxed)| *waxed == name) {
        return misc::weathering_stage_of(unwaxed).unwrap_or(0);
    }
    0
}

/// `CopperGolem.spawn(weatherState)` (`CopperGolem`):
/// `setWeatherState` (the synched `DATA_WEATHER_STATE`) + `playSpawnSound`
/// (`COPPER_GOLEM_SPAWN`, `SoundSource.NEUTRAL`).
fn set_copper_golem_weather(server: &mut beichen_state::ServerState, eid: i32, weather: u8) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::CopperGolem { weather_state, .. } = &mut mob.variant {
                *weather_state = weather;
            }
        }
    }
    // `CopperGolem.playSpawnSound` (`CopperGolem`): `this.playSound`
    // is the POSITIONAL `Level.playSound(null, x, y, z, …)` (`Entity`),
    // not the entity-bound packet, at the golem's feet and on its own level.
    let (level, pos) = match server.entity_of(eid) {
        Some(e) => (e.level, e.feet_pos()),
        None => return,
    };
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:entity.copper_golem.spawn",
        pos,
        SoundSource::Neutral,
        1.0,
        1.0,
    );
}
