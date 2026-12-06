//! Beehive / bee-nest host — `BeehiveBlock` + `BeehiveBlockEntity`.
//!
//! The stored state (occupant list, timers, honey-level math, smoke and fire
//! predicates) lives in `beichen_world::beehive`. This module owns the parts
//! that spawn or hurt entities or touch players, which the world crate cannot
//! reach:
//!
//! - `tick` — `BeehiveBlockEntity.serverTick`: occupant release
//!   timing (`tickOccupants`), the fire-nearby emergency release, and the
//!   0.5 % work sound.
//! - `release_occupant` — `releaseOccupant`: front-blocked gate,
//!   honey delivery, spawn placement, exit sound.
//! - `use_beehive` — `BeehiveBlock.useItemOn`: shears / glass
//!   bottle at honey level 5.
//! - `on_player_destroy` — `BeehiveBlock.playerDestroy`.
//! - `anger_nearby_bees` — `BeehiveBlock.angerNearbyBees`.

use beichen_world::beehive::{
    self as bh, Beehive, Occupant, ReleaseStatus,
};
use beichen_world::access::LevelAccess;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use beichen_state::level::LevelId;
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

/// Block name of the honey-level block pair (`BeehiveBlock`).
fn is_hive_name(name: &str) -> bool {
    matches!(name, "minecraft:beehive" | "minecraft:bee_nest")
}

/// `BeehiveBlockEntity.IGNORED_BEE_TAGS` (`BeehiveBlockEntity`):
/// keys dropped when a bee is stored or re-created as an occupant.
const IGNORED_BEE_TAGS: [&str; 7] = [
    "CannotEnterHiveTicks",
    "TicksSincePollination",
    "CropsGrownSincePollination",
    "hive_pos",
    "Passengers",
    "leash",
    "UUID",
];

/// Bee body half extents (`EntityType.BEE` 0.7 × 0.6).
const BEE_WIDTH: f64 = 0.7;
const BEE_HEIGHT: f64 = 0.6;

/// `Level.tickBlockEntities` for hives — the `BLOCK_ENTITIES` phase.
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        // `ServerLevel.tick`'s `emptyTime < 300` gate, as the other BE hosts.
        if !server.worlds().levels[i].entities_tick() {
            continue;
        }
        let mut hives = std::mem::take(&mut server.worlds_mut().levels[i].world.beehives);
        let mut dead = Vec::new();
        for (j, (pos, h)) in hives.iter_mut().enumerate() {
            if !server.worlds().levels[i].world.should_tick_block_entity_at(*pos) {
                continue;
            }
            let state = server.worlds().levels[i].world.block_state(*pos);
            if !is_hive_name(state.block().name()) {
                dead.push(j);
                continue;
            }
            // `BeehiveBlockEntity.serverTick`: occupants tick, then the work
            // sound. Empty hives (the common case) cost one `is_empty`.
            if h.is_empty() {
                continue;
            }
            // Fire next to an occupied hive releases everyone EMERGENCY
            // (`setChanged` → `isFireNearby`, `BeehiveBlockEntity`;
            // `updateShape` on a fire neighbour, `BeehiveBlock`).
            // Only occupied hives can release, so only they pay the 27-cell
            // probe.
            if bh::is_fire_nearby(&server.level_ctx(id), *pos) {
                emptied_all_living(server, id, *pos, h, None, ReleaseStatus::Emergency);
                continue;
            }
            // `tickOccupants`: each occupant's timer; due ones
            // release with HONEY_DELIVERED when they still carry nectar.
            let mut changed = false;
            let mut kept: Vec<bh::BeeData> = Vec::with_capacity(h.stored.len());
            for mut data in std::mem::take(&mut h.stored) {
                if data.tick() {
                    let status = if data.has_nectar() {
                        ReleaseStatus::HoneyDelivered
                    } else {
                        ReleaseStatus::BeeReleased
                    };
                    if release_occupant(server, id, *pos, &data.to_occupant(), status, h.saved_flower_pos).is_some() {
                        changed = true;
                        continue;
                    }
                }
                kept.push(data);
            }
            h.stored = kept;
            if changed {
                let world = &mut server.worlds_mut().levels[i].world;
                bh::persist(world, *pos, h, state.block().name());
            }
            // `serverTick` work sound: `level.getRandom().nextDouble() < 0.005`.
            if !h.is_empty() && server.game_rng().next_f64() < 0.005 {
                crate::entities::broadcast_sound(
                    server,
                    id,
                    "minecraft:block.beehive.work",
                    Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5),
                    SoundSource::Blocks,
                    1.0,
                    1.0,
                );
            }
        }
        for j in dead.into_iter().rev() {
            hives.swap_remove(j);
        }
        server.worlds_mut().levels[i].world.beehives = hives;
    }
}

/// `BeehiveBlockEntity.releaseOccupant` for one stored bee.
/// Returns true when the bee left the hive (spawned, or the spawn itself
/// succeeded), so the caller drops the occupant.
fn release_occupant(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    occupant: &Occupant,
    status: ReleaseStatus,
    saved_flower_pos: Option<BlockPos>,
) -> Option<i32> {
    let state = server.worlds().levels[level.0 as usize].world.block_state(pos);
    // `BeehiveBlockEntity.releaseBee`: `BEES_STAY_IN_HIVE` keeps every non-emergency bee
    // in. Rain sets it (`WeatherAttributes`), and the day track ORs it (`Timelines`).
    let dimension = &server.level(level).dimension_name;
    let biome = crate::spawning::biome_name_at(server, level, pos);
    let day_time = server.level(level).world.level_dat.time_of_day.rem_euclid(24000);
    let stays = beichen_world::environment::bees_stay_in_hive(&dimension, biome, day_time, server.core().weather_rain);
    if stays && status != ReleaseStatus::Emergency {
        return None;
    }
    let blocked = bh::front_blocked(&server.level_ctx(level), pos, state);
    if blocked && status != ReleaseStatus::Emergency {
        return None;
    }
    let bee_name = occupant
        .entity_nbt
        .get_str("id")
        .unwrap_or("minecraft:bee")
        .to_string();
    let (x, y, z) = bh::release_position(pos, state, blocked, BEE_WIDTH, BEE_HEIGHT);
    let mut nbt = occupant.entity_nbt.clone();
    for key in IGNORED_BEE_TAGS {
        nbt.remove(key);
    }
    // `setHivePos(hivePos)` (`createEntity`): the bee remembers
    // this hive, the key `Occupant.of` stripped.
    nbt.insert(
        "hive_pos",
        mc_nbt::Tag::IntArray(vec![pos.x, pos.y, pos.z]),
    );
    if status == ReleaseStatus::HoneyDelivered {
        // `bee.dropOffNectar()` (`Bee`): the released bee is empty.
        nbt.insert("HasNectar", mc_nbt::Tag::Byte(0));
        // `HONEY_DELIVERED` honey bump: one level, two on a 1/100
        // roll, capped at 5 by `honey_bump`.
        let roll = if server.game_rng().next_int(100) == 0 { 0 } else { 1 };
        let bumped = bh::honey_bump(state, roll);
        if bumped != state {
            beichen_world::LevelAccess::set_block(
                &mut server.level_ctx(level),
                pos,
                bumped,
                beichen_world::update::flags::UPDATE_ALL,
            );
        }
    }
    // `savedFlowerPos`: 90 % of released bees re-take the flower.
    if let Some(flower) = saved_flower_pos {
        if !nbt.get_compound("flower_pos").is_some() && server.game_rng().next_f32() < 0.9 {
            nbt.insert("flower_pos", mc_nbt::Tag::IntArray(vec![flower.x, flower.y, flower.z]));
        }
    }
    let spawned = crate::mobs::summon_from_nbt(server, level, &bee_name, Vec3::new(x, y, z), &nbt).ok();
    if spawned.is_some() {
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:block.beehive.exit",
            Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            SoundSource::Blocks,
            1.0,
            1.0,
        );
    }
    spawned
}

/// `BeehiveBlockEntity.addOccupant(bee)` (`BeehiveBlockEntity`): the bee at `eid`
/// enters the hive at `hive` when the hive has room. Its entity NBT, with `IGNORED_BEE_TAGS`
/// stripped (`Occupant.of`), is stored with the minimum stay (2400 ticks with nectar, else 600).
/// The hive keeps the bee's flower position when it has none, or when a coin flip says so
/// (`bee.hasSavedFlowerPos() && (!hive.hasSavedFlowerPos() || nextBoolean())`). The sound plays at
/// the hive's block corner, as `level.playSound(null, x, y, z, ...)` does, the block-change game
/// event fires, and the bee is removed. Passengers and leashes are not ejected: the port's bees
/// carry neither. Returns `false` when there is no hive or it is full.
pub fn enter_hive(server: &mut beichen_state::ServerState, eid: i32, hive: BlockPos) -> bool {
    let (level, mut nbt, has_nectar, flower) = {
        let Some(bee) = server.entity_of(eid) else { return false };
        let beichen_player::entity::store::EntData::Mob(mob) = &bee.data else { return false };
        let beichen_player::entity::living::MobVariant::Bee { has_nectar, flower_pos, .. } = &mob.variant else {
            return false;
        };
        (bee.level, beichen_player::entity::nbt::entity_to_nbt(bee), *has_nectar, *flower_pos)
    };
    for key in IGNORED_BEE_TAGS {
        nbt.remove(key);
    }
    let idx = level.0 as usize;
    let Some(slot) = server.worlds().levels[idx].world.beehives.iter().position(|(p, _)| *p == hive) else {
        return false;
    };
    if server.worlds().levels[idx].world.beehives[slot].1.is_full() {
        return false;
    }
    let hive_has_flower = server.worlds().levels[idx].world.beehives[slot].1.saved_flower_pos.is_some();
    let coin = flower.is_some() && hive_has_flower && server.level_mut(level).world_ticks.random.next_boolean();
    let keeps_flower = flower.is_some() && (!hive_has_flower || coin);
    let min_ticks = if has_nectar {
        bh::MIN_OCCUPATION_TICKS_NECTAR
    } else {
        bh::MIN_OCCUPATION_TICKS_NECTARLESS
    };
    let mut h = std::mem::take(&mut server.worlds_mut().levels[idx].world.beehives[slot].1);
    h.store_bee(Occupant { entity_nbt: nbt, ticks_in_hive: 0, min_ticks_in_hive: min_ticks });
    if keeps_flower {
        h.saved_flower_pos = flower;
    }
    let name = server.worlds().levels[idx].world.block_state(hive).block().name();
    bh::persist(&mut server.worlds_mut().levels[idx].world, hive, &h, name);
    server.worlds_mut().levels[idx].world.beehives[slot].1 = h;
    let block_corner = Vec3::new(hive.x as f64, hive.y as f64, hive.z as f64);
    crate::entities::broadcast_sound(server, level, "minecraft:block.beehive.enter", block_corner, SoundSource::Blocks, 1.0, 1.0);
    let state = server.worlds().levels[idx].world.block_state(hive);
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        hive,
        beichen_world::game_event::GameEventCtx::of_state(Some(state)),
    );
    beichen_gameplay_world::leash::drop_leash(server, eid, true);
    crate::entities::remove_entity(server, eid);
    true
}

/// `BeehiveBlockEntity.emptyAllLivingFromHive` plus the
/// `Bee.setTarget` / `setStayOutOfHiveCountdown` branch: release
/// every occupant, and when a player caused it and the hive is not smoked,
/// anger the released bees at that player.
fn emptied_all_living(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    h: &mut Beehive,
    player: Option<i32>,
    status: ReleaseStatus,
) {
    let state = server.worlds().levels[level.0 as usize].world.block_state(pos);
    let saved = h.saved_flower_pos;
    let mut kept = Vec::new();
    let mut released: Vec<i32> = Vec::new();
    for data in std::mem::take(&mut h.stored) {
        match release_occupant(server, level, pos, &data.to_occupant(), status, saved) {
            Some(eid) => released.push(eid),
            None => kept.push(data),
        }
    }
    h.stored = kept;
    let world = &mut server.worlds_mut().levels[level.0 as usize].world;
    bh::persist(world, pos, h, state.block().name());
    let Some(player_eid) = player else { return };
    // `isSedated` (`CampfireBlock.isSmokeyPos`): a smoked hive calms the bees,
    // which stay out instead of targeting the player.
    let sedated = bh::is_smokey_pos(&server.level_ctx(level), pos);
    for eid in released {
        if sedated {
            if let Some(e) = server.entity_of_mut(eid) {
                if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
                    if let beichen_player::entity::living::MobVariant::Bee { cannot_enter_hive_ticks, .. } =
                        &mut mob.variant
                    {
                        *cannot_enter_hive_ticks = 400;
                    }
                }
            }
        } else {
            anger_bee_at(server, eid, player_eid);
        }
    }
}

/// `Bee.setTarget(player)` (`BeehiveBlockEntity`, `BeehiveBlock`). The persistent
/// anger timer starts on the bee's next tick, once the target is new (`Bee::update_persistent_anger`).
fn anger_bee_at(server: &mut beichen_state::ServerState, bee_eid: i32, player_eid: i32) {
    crate::mobs::set_mob_target(server, bee_eid, Some(player_eid));
}

/// `BeehiveBlock.angerNearbyBees` (`BeehiveBlock`):
/// each bee gets a random player in the same level and 17×13×17 box around the hive,
/// if it has none. Bees with an anger target already keep it.
pub fn anger_nearby_bees(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let (min, max) = (
        Vec3::new(pos.x as f64 - 8.0, pos.y as f64 - 6.0, pos.z as f64 - 8.0),
        Vec3::new(pos.x as f64 + 9.0, pos.y as f64 + 7.0, pos.z as f64 + 9.0),
    );
    let mut bees: Vec<i32> = Vec::new();
    let mut players: Vec<i32> = Vec::new();
    for e in server.level(level).entities.iter() {
        if e.removed {
            continue;
        }
        let p = e.pos;
        if p.x < min.x || p.x > max.x || p.y < min.y || p.y > max.y || p.z < min.z || p.z > max.z {
            continue;
        }
        if e.kind.type_name() == "minecraft:bee" {
            bees.push(e.eid);
        }
    }
    for (&eid, player) in &server.players().players {
        if player.level != level {
            continue;
        }
        let p = player.pos;
        if p.x >= min.x && p.x <= max.x && p.y >= min.y && p.y <= max.y && p.z >= min.z && p.z <= max.z {
            players.push(eid);
        }
    }
    if bees.is_empty() || players.is_empty() {
        return;
    }
    for bee in bees {
        // `bee.getTarget() == null` (`BeehiveBlock`).
        let untargeted = server
            .entity_of(bee)
            .map(|e| match &e.data {
                beichen_player::entity::store::EntData::Mob(mob) => mob.ai.state.target.is_none(),
                _ => false,
            })
            .unwrap_or(false);
        if untargeted {
            let pick = players[server.game_rng().next_int(players.len() as i32) as usize];
            anger_bee_at(server, bee, pick);
        }
    }
}

/// `BeehiveBlock.useItemOn` for a hive clicked with `stack`.
/// Returns true when the click was consumed; a non-shear, non-bottle item or
/// a hive below honey level 5 falls through (`super.useItemOn`).
pub fn use_beehive(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, stack: &ItemStack) -> bool {
    use beichen_world::LevelAccess as _;
    let level = server.player_level(eid);
    let state = server.worlds().levels[level.0 as usize].world.block_state(pos);
    let honey = bh::honey_level(state);
    if honey < 5 {
        return false;
    }
    let name = stack.item.name();
    let hive_empty = {
        let world = &server.worlds().levels[level.0 as usize].world;
        world.beehive(pos).map(|h| h.is_empty()).unwrap_or(true)
    };
    let _ = hive_empty;
    let (center, player_pos) = (
        Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
        server.players().players.get(&eid).map(|p| p.pos).unwrap_or(center_of(pos)),
    );
    let emptied = if name == "minecraft:shears" {
        // `dropHoneycomb` → `minecraft:harvest/beehive` (three honeycombs).
        drop_honeycomb(server, level, pos, eid);
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:block.beehive.shear",
            player_pos,
            SoundSource::Blocks,
            1.0,
            1.0,
        );
        beichen_gameplay_world::items::hurt_hand(server, eid, hand, 1);
        true
    } else if name == "minecraft:glass_bottle" {
        // `itemStack.shrink(1)` + `player.setItemInHand(HONEY_BOTTLE)` /
        // inventory add or drop — the `createFilledResult` seam the cauldron
        // uses for the same hand-stack swap (`BeehiveBlock`).
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:item.bottle.fill",
            player_pos,
            SoundSource::Blocks,
            1.0,
            1.0,
        );
        give_honey_bottle(server, eid, hand);
        // `level.gameEvent(player, GameEvent.FLUID_PICKUP, pos)`
        // (`BeehiveBlock`), after the bottle swap.
        server.level_ctx(level).game_event_at(
            beichen_world::game_event::GameEvent::FLUID_PICKUP,
            pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
        true
    } else {
        false
    };
    if !emptied {
        return false;
    }
    let _ = center;
    if !bh::is_smokey_pos(&server.level_ctx(level), pos) {
        // `if (this.hiveContainsBees(level, pos)) angerNearbyBees` then
        // `releaseBeesAndResetHoneyLevel(EMERGENCY)`.
        let has_bees = server.worlds().levels[level.0 as usize]
            .world
            .beehive(pos)
            .map(|h| !h.is_empty())
            .unwrap_or(false);
        if has_bees {
            anger_nearby_bees(server, level, pos);
        }
        release_bees_and_reset_honey(server, level, pos, Some(eid), ReleaseStatus::Emergency);
    } else {
        // Smoked: `resetHoneyLevel` only; the bees stay.
        reset_honey_level(server, level, pos);
    }
    true
}

/// `BeehiveBlock.resetHoneyLevel`.
fn reset_honey_level(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let state = server.worlds().levels[level.0 as usize].world.block_state(pos);
    let reset = bh::reset_honey_level(state);
    if reset != state {
        beichen_world::LevelAccess::set_block(
            &mut server.level_ctx(level),
            pos,
            reset,
            beichen_world::update::flags::UPDATE_ALL,
        );
    }
}

/// `BeehiveBlock.releaseBeesAndResetHoneyLevel`: reset the honey
/// level first, then empty the hive.
pub fn release_bees_and_reset_honey(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    player: Option<i32>,
    status: ReleaseStatus,
) {
    reset_honey_level(server, level, pos);
    let Some(mut h) = server.worlds().levels[level.0 as usize].world.beehives.iter().position(|(p, _)| *p == pos).map(|i| {
        std::mem::take(&mut server.worlds_mut().levels[level.0 as usize].world.beehives[i].1)
    }) else {
        return;
    };
    emptied_all_living(server, level, pos, &mut h, player, status);
    if let Some(slot) = server.worlds_mut().levels[level.0 as usize].world.beehives.iter_mut().find(|(p, _)| *p == pos) {
        slot.1 = h;
    }
}

/// `BeehiveBlock.playerDestroy`: called when a player breaks the
/// hive, with the hive's stored state and block state captured before the block was removed.
/// Silk touch (`PREVENTS_BEE_SPAWNS_WHEN_MINING`) keeps the bees in the item;
/// otherwise they are released EMERGENCY and angered at the breaker. The
/// `BEE_NEST_DESTROYED` trigger runs on every break — the bees-inside count is taken
/// before the release, and the trigger sits outside the silk-touch gate in vanilla.
pub fn on_player_destroy(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    level: LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    tool: &ItemStack,
    silk_touch: bool,
    stored: Option<Beehive>,
) {
    let Some(mut h) = stored else { return };
    let bees_inside = h.occupant_count() as i32;
    if !silk_touch {
        emptied_all_living(server, level, pos, &mut h, Some(player_id), ReleaseStatus::Emergency);
        anger_nearby_bees(server, level, pos);
    }
    beichen_gameplay_world::advancements::bee_nest_destroyed(server, player_id, state, tool, bees_inside);
}

/// `dropFromBlockInteractLootTable(level, HARVEST_BEEHIVE, …)` → the drop lands
/// at the hive's position (`popResource`).
fn drop_honeycomb(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, eid: i32) {
    let tool = server
        .players().players
        .get(&eid)
        .map(|p| p.inventory.main_hand().0.clone().unwrap_or(mc_loot::EMPTY_STACK))
        .unwrap_or(mc_loot::EMPTY_STACK);
    drop_honeycomb_with_tool(server, level, pos, &tool, Some(eid));
}

/// `BeehiveBlock.dropHoneycomb(level, tool, state, …, pos)` (`BeehiveBlock:…`): the `harvest/beehive` table
/// with the given tool, dropped at the hive.
pub fn drop_honeycomb_with_tool(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, tool: &ItemStack, entity: Option<i32>) {
    if !beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::BLOCK_DROPS,
    ) {
        return;
    }
    let state = server.worlds().levels[level.0 as usize].world.block_state(pos);
    let drops = beichen_gameplay_world::blocks::roll_block_interact_loot(server, level, "minecraft:harvest/beehive", pos, state, Some(tool), entity);
    for stack in drops {
        crate::entities::spawn_item_entity(
            server,
            level,
            Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            stack,
        );
    }
}

/// `player.getInventory().add(new ItemStack(HONEY_BOTTLE))` when the bottle
/// stack is spent, else the bottle replaces the hand stack
/// (`BeehiveBlock`).
fn give_honey_bottle(server: &mut beichen_state::ServerState, eid: i32, hand: u8) {
    let Some(honey) = mc_data::item::Item::from_name("minecraft:honey_bottle") else { return };
    let stack = ItemStack { item: honey, count: 1, patch: Default::default() };
    beichen_gameplay_world::cauldron::create_filled_result(server, eid, hand, stack);
}

fn center_of(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
}

/// Whether `pos` holds a beehive or nest with honey level 5 or more (`BlockTags.BEEHIVES` with `HONEY_LEVEL`, the
/// gate both `ShearsDispenseItemBehavior.tryShearBeehive` and the glass bottle branch test).
pub fn full_hive_at(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let state = server.worlds().levels[level.0 as usize].world.block_state(pos);
    is_hive_name(state.block().name()) && bh::honey_level(state) >= 5
}

/// `ShearsDispenseItemBehavior.tryShearBeehive` (`ShearsDispenseItemBehavior:…`) for a full hive: the shear
/// sound, the honeycomb loot with the dispensed shears as the tool, the emergency release with no player, and
/// `SHEAR` at the hive. Returns false (and does nothing) for any other block.
pub fn shear_full_hive(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, tool: &ItemStack) -> bool {
    use beichen_world::LevelAccess as _;
    if !full_hive_at(server, level, pos) {
        return false;
    }
    crate::entities::broadcast_sound(server, level, "minecraft:block.beehive.shear", center_of(pos), SoundSource::Blocks, 1.0, 1.0);
    drop_honeycomb_with_tool(server, level, pos, tool, None);
    release_bees_and_reset_honey(server, level, pos, None, ReleaseStatus::Emergency);
    server.level_ctx(level).game_event_at(beichen_world::game_event::GameEvent::SHEAR, pos, beichen_world::game_event::GameEventCtx::default());
    true
}

/// The glass bottle's full-hive branch (`DispenseItemBehavior:…`): `releaseBeesAndResetHoneyLevel` with
/// `BEE_RELEASED` and no player. The caller takes the honey bottle. Returns false for any other block.
pub fn release_full_hive_for_bottle(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    if !full_hive_at(server, level, pos) {
        return false;
    }
    release_bees_and_reset_honey(server, level, pos, None, ReleaseStatus::BeeReleased);
    true
}
