//! `WanderingTraderSpawner` — the periodic wandering-trader spawn
//! (`WanderingTraderSpawner`).
//!
//! Rules ported: a 24000-tick delay between attempts, a spawn chance that
//! starts at 25% and grows by 25% per failed attempt (capped at 75%, reset
//! to 25% on a successful roll), the `RULE_DO_TRADER_SPAWNING` gate, a
//! random player as the anchor, up to 10 placement attempts inside a 48-block
//! square at the surface, `DespawnDelay` 48000 on the spawned trader and the
//! two leashed trader llamas (`spawn` →
//! `tryToSpawnLlamaFor(level, trader, 4)` twice).

use mc_data::math::{BlockPos, Vec3};

use beichen_player::entity::store::EntData;
use beichen_state::level::LevelId;

/// `WanderingTraderSpawner.DEFAULT_SPAWN_DELAY`.
const DEFAULT_SPAWN_DELAY: i32 = 24000;
/// `MIN_SPAWN_CHANCE` / `MAX_SPAWN_CHANCE` / `SPAWN_CHANCE_INCREASE`.
const MIN_SPAWN_CHANCE: i32 = 25;
const MAX_SPAWN_CHANCE: i32 = 75;
const SPAWN_CHANCE_INCREASE: i32 = 25;
/// `NUMBER_OF_SPAWN_ATTEMPTS`.
const SPAWN_ATTEMPTS: i32 = 10;
/// The trader's `DespawnDelay` after a spawn (`WanderingTrader`).
pub const SPAWNED_DESPAWN_DELAY: i32 = 48000;

/// `<world>/data/minecraft/wandering_trader.dat` (`WanderingTraderData.TYPE`,
/// `WanderingTraderData`).
const TRADER_FILE: &str = "data/minecraft/wandering_trader.dat";

/// Per-level spawner state: `WanderingTraderData` (`WanderingTraderData`),
/// whose default is `spawnDelay` 24000 and `spawnChance` 25.
///
/// Persisted in `<world>/data/minecraft/wandering_trader.dat` as
/// `{data:{spawn_delay, spawn_chance}}` (the `SavedData` envelope), so a
/// restart does not restart the 24000-tick countdown — the port kept it in
/// memory only.
pub use beichen_state::misc_state::TraderSpawner;

/// Read `wandering_trader.dat` into the level (`SavedDataStorage`'s load).
pub fn load(server: &mut beichen_state::ServerState, level: LevelId) {
    let path = server.level(level).world.dir.join(TRADER_FILE);
    let Ok(bytes) = std::fs::read(&path) else { return };
    let Ok((_name, root)) = mc_nbt::read_gzip_named(&bytes) else { return };
    let Some(data) = root.get_compound("data") else { return };
    server.level_mut(level).trader_spawner = TraderSpawner::from_nbt(data);
}

/// Write `wandering_trader.dat` when dirty (`SavedData.save`).
pub fn save(server: &mut beichen_state::ServerState, level: LevelId) {
    let state = server.level(level).trader_spawner;
    if !state.dirty {
        return;
    }
    server.level_mut(level).trader_spawner.dirty = false;
    let mut root = mc_nbt::Compound::new();
    root.insert("data", mc_nbt::Tag::Compound(state.to_nbt()));
    root.put_int("DataVersion", mc_world::DATA_VERSION);
    let Ok(bytes) = mc_nbt::write_gzip_named("", &root) else { return };
    let path = server.level(level).world.dir.join(TRADER_FILE);
    beichen_world::fswriter::write_atomic(path, bytes, "wandering_trader");
}

/// `WanderingTraderSpawner.tick` — one attempt when the delay runs out.
///
/// `MinecraftServer.createLevels` gives the spawner to the overworld only
/// (`MinecraftServer`): the nether and the end never tick it.
pub fn tick(server: &mut beichen_state::ServerState, level: LevelId) {
    if level != LevelId::OVERWORLD {
        return;
    }
    // `WanderingTraderSpawner.tick`'s `level.getGameRules().get(
    // SPAWN_WANDERING_TRADERS)` (`WanderingTraderSpawner`).
    if !beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::SPAWN_WANDERING_TRADERS)
    {
        return;
    }
    let state = server.level(level).trader_spawner;
    let delay = state.delay - 1;
    if delay > 0 {
        server.level_mut(level).trader_spawner.set_delay(delay);
        return;
    }
    // `chanceToSpawn` is the chance before this tick; the stored chance is the
    // raised one (`WanderingTraderSpawner`).
    let chance_to_spawn = state.spawn_chance;
    let raised = (chance_to_spawn + SPAWN_CHANCE_INCREASE).clamp(MIN_SPAWN_CHANCE, MAX_SPAWN_CHANCE);
    {
        let s = &mut server.level_mut(level).trader_spawner;
        s.set_delay(DEFAULT_SPAWN_DELAY);
        s.set_chance(raised);
    }
    // `if (this.random.nextInt(100) <= chanceToSpawn)`.
    if server.game_rng().next_int(100) > chance_to_spawn {
        return;
    }
    // `if (this.spawn(level)) data.setSpawnChance(25)`.
    if spawn(server, level) {
        server.level_mut(level).trader_spawner.set_chance(MIN_SPAWN_CHANCE);
    }
}

/// `WanderingTraderSpawner.spawn` (`WanderingTraderSpawner`): `true`
/// when the attempt is over (no player to anchor on, or a trader spawned),
/// `false` when it failed (the 1-in-10 gate, no position, no trader).
fn spawn(server: &mut beichen_state::ServerState, level: LevelId) -> bool {
    // `level.getRandomPlayer()` (`ServerLevel`) draws from the
    // living players of the level; `null` returns true.
    let players = random_player_candidates(server, level);
    if players.is_empty() {
        return true;
    }
    let pick = server.game_rng().next_int(players.len() as i32).max(0) as usize;
    let player_id = players[pick.min(players.len() - 1)];
    // `if (this.random.nextInt(10) != 0) return false;`.
    if server.game_rng().next_int(10) != 0 {
        return false;
    }
    let Some(player_pos) = server.players().players.get(&player_id).map(|p| p.pos) else { return false };
    let player_block = BlockPos::new(
        player_pos.x.floor() as i32,
        player_pos.y.floor() as i32,
        player_pos.z.floor() as i32,
    );
    // `poiManager.find(p -> p.is(MEETING), p -> true, playerPos, 48,
    // Occupancy.ANY).orElse(playerPos)`: the nearest MEETING POI
    // within 48 blocks is the reference point, not the player.
    let reference = server
        .level_mut(level)
        .poi
        .find(
            |t: &'static beichen_world::poi::PoiTypeDef| t.name == "minecraft:meeting",
            |_| true,
            player_block,
            48,
            beichen_world::poi::Occupancy::Any,
        )
        .unwrap_or(player_block);
    let Some(pos) = find_spawn_position_near(server, level, reference, 48) else { return false };
    // `if (!this.hasEnoughSpace(level, spawnPosition))`: the
    // `2 x 3 x 2` box from the spawn position must be collision-free.
    if !has_enough_space(server, level, pos) {
        return false;
    }
    // `if (level.getBiome(spawnPosition).is(WITHOUT_WANDERING_TRADER_SPAWNS))
    // return false;`.
    if biome_in_tag(server, level, pos, "minecraft:without_wandering_trader_spawns") {
        return false;
    }
    // `trader.setWanderTarget(referencePos)` + `trader.setHomeTo(referencePos,
    // 16)`.
    spawn_trader(server, level, pos).is_some_and(|eid| {
        set_home_and_wander(server, eid, reference);
        true
    })
}

/// `WanderingTraderSpawner.hasEnoughSpace`: every cell of
/// `BlockPos.betweenClosed(spawnPos, spawnPos.offset(1, 2, 1))` must have an
/// empty collision shape (`state.getCollisionShape(level, pos).isEmpty()`).
pub fn has_enough_space(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let world = &server.level(level).world;
    for dx in 0..=1 {
        for dy in 0..=2 {
            for dz in 0..=1 {
                let p = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
                // A moving piston's shape comes from its block entity; without
                // one vanilla reads `Shapes.empty()` (`MovingPistonBlock`).
                let blocked = match world.moving_piston(p) {
                    Some(m) => !m.collision_shape().is_empty(),
                    None => !world.block_state(p).collision_shape().is_empty(),
                };
                if blocked {
                    return false;
                }
            }
        }
    }
    true
}

/// `ServerLevel.getPlayers(LivingEntity::isAlive)` (`ServerLevel`):
/// the living players of `level`, in the order the server holds them.
pub fn random_player_candidates(server: &beichen_state::ServerState, level: LevelId) -> Vec<i32> {
    server
        .players().players
        .iter()
        .filter(|(_, p)| p.level == level && !p.dead && p.health > 0.0)
        .map(|(eid, _)| *eid)
        .collect()
}

/// `level.getBiome(pos).is(BiomeTags.X)` for the wandering-trader tag.
fn biome_in_tag(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, tag: &str) -> bool {
    let name = crate::spawning::biome_name_at(server, level, pos);
    let Some(id) = mc_data::synced::entry_id("minecraft:worldgen/biome", &name) else {
        return false;
    };
    mc_data::tags::contains("minecraft:worldgen/biome", tag, id)
}

/// `WanderingTrader.setWanderTarget(BlockPos)` (`WanderingTrader`)
/// and `PathfinderMob.setHomeTo(pos, radius)` (`PathfinderMob`,
/// which also drops the navigation to re-path from the new home).
fn set_home_and_wander(server: &mut beichen_state::ServerState, eid: i32, home: BlockPos) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    if let beichen_player::entity::living::MobVariant::WanderingTrader { wander_target, .. } =
        &mut mob.variant
    {
        *wander_target = Some(home);
    }
    // `setHomeTo(pos, 16)`: `restrictTo` + the home radius, which the
    // port keeps on the AI body.
    mob.ai.state.home_pos = home;
    mob.ai.state.home_radius = 16;
    mob.ai.state.wander_target = Some(home);
}

/// `WanderingTraderSpawner.spawn` — build the trader with its three trade
/// sets and `DespawnDelay` 48000.
pub fn spawn_trader(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<i32> {
    let offers = trader_offers(server);
    let entity_pos = Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
    let mut mob = beichen_player::entity::living::MobData::new("minecraft:wandering_trader")?;
    if let beichen_player::entity::living::MobVariant::WanderingTrader {
        offers: live,
        offers_init,
        despawn_delay,
        ..
    } = &mut mob.variant
    {
        *live = offers;
        // `WanderingTrader.updateTrades` ran — the three sets are on file.
        *offers_init = true;
        *despawn_delay = SPAWNED_DESPAWN_DELAY;
    }
    let eid = crate::entities::spawn_entity(
        server,
        level,
        EntData::Mob(Box::new(mob)),
        entity_pos,
        Vec3::default(),
        0.0,
        0.0,
        None,
    );
    // `WanderingTraderSpawner.spawn`: two leashed trader llamas,
    // `tryToSpawnLlamaFor(level, trader, 4)` twice.
    for _ in 0..2 {
        try_to_spawn_llama_for(server, level, eid, 4);
    }
    Some(eid)
}

/// `WanderingTraderSpawner.tryToSpawnLlamaFor`: a surface
/// position within `radius`, a `minecraft:trader_llama`, leashed to the
/// trader.
fn try_to_spawn_llama_for(server: &mut beichen_state::ServerState, level: LevelId, trader: i32, radius: i32) {
    let Some(trader_pos) = server.entity_of(trader).map(|e| e.pos) else { return };
    let anchor = BlockPos::new(
        trader_pos.x.floor() as i32,
        trader_pos.y.floor() as i32,
        trader_pos.z.floor() as i32,
    );
    let Some(pos) = find_spawn_position_near(server, level, anchor, radius) else {
        return;
    };
    let llama_pos = Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
    let Some(llama) =
        crate::mobs::interact::spawn_mob_at(server, level, "minecraft:trader_llama", llama_pos)
    else {
        return;
    };
    // `traderLlama.setDespawnDelay(48000)` (`WanderingTraderSpawner`).
    if let Some(e) = server.entity_of_mut(llama) {
        if let EntData::Mob(mob) = &mut e.data {
            if let beichen_player::entity::living::MobVariant::TraderLlama {
                despawn_delay,
                ..
            } = &mut mob.variant
            {
                *despawn_delay = SPAWNED_DESPAWN_DELAY;
            }
        }
    }
    // `llama.setLeashedTo(trader, true)`.
    beichen_gameplay_world::leash::tie_to(
        server,
        llama,
        beichen_player::entity::leash::LeashHolder::Entity(trader),
    );
}

/// The three `wandering_trader` trade sets (`WanderingTrader.updateTrades`,
/// `WanderingTrader`).
fn trader_offers(server: &mut beichen_state::ServerState) -> mc_protocol::item::MerchantOffers {
    let mut offers = mc_protocol::item::MerchantOffers::new();
    let Some(reg) = mc_loot::trade_registry() else { return offers };
    let seed = server.game_rng().next_int(i32::MAX) as u64;
    use rand::SeedableRng;
    let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
    for set in [
        "minecraft:wandering_trader/buying",
        "minecraft:wandering_trader/uncommon",
        "minecraft:wandering_trader/common",
    ] {
        let set_offers = reg.offers(set, None, &mut rng, &mut mc_loot::NoOrigin);
        for offer in set_offers.iter() {
            offers.push(offer.copy_offer());
        }
    }
    offers
}

/// `WanderingTraderSpawner.findSpawnPositionNear` (`WanderingTraderSpawner`):
/// up to 10 columns of the `radius` square around `pos`, each at the column's
/// heightmap row and accepted only by
/// `SpawnPlacementType.isSpawnPositionOk`.
///
/// The row is `level.getHeight(SpawnPlacements.getHeightmapType(
/// EntityTypes.WANDERING_TRADER), x, z)`. `getHeightmapType` returns
/// the registered map of the type (`SpawnPlacements`), and the
/// trader registers `ON_GROUND` with `Heightmap.Types.MOTION_BLOCKING_NO_LEAVES`
/// (`SpawnPlacements`) — not `WORLD_SURFACE`, which is what an earlier
/// note here claimed. `Level.getHeight` (`Level`) is
/// `ChunkAccess.getHeight(type, x & 15, z & 15) + 1` (`ChunkAccess`,
/// i.e. `getFirstAvailable - 1` plus the 1 back, so the column's first available
/// row) and the level's min Y when the chunk is not resident.
///
/// The nine-block window this port used to scan down from `pos.y + 8` is not
/// vanilla: it put the trader in a cave or under a roof with the player. Only
/// `x`/`z` come from the reference position; the row is the candidate column's
/// own surface, so a player below ground keeps the trader above it.
fn find_spawn_position_near(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    radius: i32,
) -> Option<BlockPos> {
    // `SpawnPlacements.getPlacementType(EntityTypes.WANDERING_TRADER)`
    // (`SpawnPlacements`) — the id the placement table is keyed by.
    let type_id = mc_data::entity::EntityType::from_name("minecraft:wandering_trader")?.0;
    let min_y = server.level(level).spec.min_y;
    for _ in 0..SPAWN_ATTEMPTS {
        //  — two draws, x then z, per attempt.
        let x = pos.x + server.game_rng().next_int(radius * 2) - radius;
        let z = pos.z + server.game_rng().next_int(radius * 2) - radius;
        // `Level.getHeight` (`Level`): the column's
        // `MOTION_BLOCKING_NO_LEAVES` first-available row over a resident
        // chunk, `getMinY()` without one. `World::top_solid_opt` is that
        // heightmap read (`state.rs`, "first air above the topmost
        // MOTION_BLOCKING_NO_LEAVES-adjacent block").
        let y = server
            .level(level)
            .world
            .top_solid_opt(x, z)
            .unwrap_or(min_y);
        let spawn_pos = BlockPos::new(x, y, z);
        // `wanderingTraderSpawnType.isSpawnPositionOk(level, spawnPos,
        // EntityTypes.WANDERING_TRADER)` —
        // `SpawnPlacementTypes.ON_GROUND` (`SpawnPlacementTypes`).
        if crate::spawning::is_spawn_position_ok(server, level, type_id, spawn_pos) {
            return Some(spawn_pos);
        }
    }
    None
}

/// `WanderingTrader.maybeDespawn` (`WanderingTrader`):
/// `if (despawnDelay > 0 && !isTrading() && --despawnDelay == 0) discard()`.
/// A player standing in the trade screen holds the countdown.
pub fn maybe_despawn(server: &mut beichen_state::ServerState, eid: i32) {
    if crate::merchant::is_trading(server, eid) {
        return;
    }
    let Some(e) = server.entity_of(eid) else { return };
    let EntData::Mob(mob) = &e.data else { return };
    let beichen_player::entity::living::MobVariant::WanderingTrader { despawn_delay, .. } =
        &mob.variant
    else {
        return;
    };
    if *despawn_delay <= 0 {
        return;
    }
    let delay = despawn_delay - 1;
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let beichen_player::entity::living::MobVariant::WanderingTrader {
                despawn_delay, ..
            } = &mut mob.variant
            {
                *despawn_delay = delay;
            }
        }
    }
    if delay == 0 {
        crate::entities::remove_entity(server, eid);
    }
}
