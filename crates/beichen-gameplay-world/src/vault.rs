//! `VaultBlock.useItemOn` and `VaultBlockEntity.Server` (`VaultBlockEntity`),
//! with the `VaultState` transitions (`VaultState`).
//!
//! The data and its NBT codec live in `beichen_world::vault`; this module is the
//! driver. `tick` is the `BLOCK_ENTITIES` system: it walks `World.vaults` once per
//! tick (the ticker `VaultBlock.getTicker` returns), and the state machine only
//! does work when `gameTime >= stateUpdatingResumesAt`, which every transition
//! pushes 14 or 20 ticks ahead. A player scan therefore runs at most once per
//! 20 ticks per vault, over a per-level snapshot taken only when a vault is due,
//! with a box pre-filter before the sphere test (`closerThan`). Nothing is sent
//! unless a value changed: the block update goes out only when the shared data
//! (display item, connected players) is dirty.
//!
//! Port notes: the client-side `VaultBlockEntity.Client` (particles, ambient
//! sound, display spin) runs on the client and has no server half. `ITEM_USED`
//! (`VaultBlockEntity`) is not in the minimal stats store and is omitted.

use beichen_world::blocks::{prop, set};
use crate::entities::{step_actor, with_step_actor, SoundSource};
use beichen_world::vault::{
    same_item_same_components, VaultBlockEntity, VaultConfig, VaultSharedData,
    VaultState,
};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;
use uuid::Uuid;

use beichen_state::level::LevelId;

const UNLOCKING_DELAY_TICKS: i64 = 14;
const STATE_UPDATE_DELAY_TICKS: i64 = 20;
const INSERT_FAIL_SOUND_BUFFER_TICKS: i64 = 15;
const BLOCKS_SOURCE: SoundSource = SoundSource::Blocks;
const LIGHT_BELOW_SHUTTER: f64 = 1.2;

/// One player as `PlayerDetector.INCLUDING_CREATIVE_PLAYERS` reads it.
#[derive(Clone, Copy)]
struct PlayerSnap {
    uuid: Uuid,
    /// `Player.blockPosition()`.
    block: BlockPos,
    spectator: bool,
}

/// `Level.tickBlockEntities` for `VaultBlockEntity` (`VaultBlock.getTicker`, server half).
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        // `Level.tickBlockEntities` runs inside `ServerLevel.tick`'s `emptyTime < 300` gate.
        if !server.worlds().levels[i].entities_tick() || server.worlds().levels[i].world.vaults.is_empty() {
            continue;
        }
        let game_time = server.worlds().levels[i].world_ticks.game_time();
        let due = server.worlds().levels[i]
            .world
            .vaults
            .iter()
            .any(|(_, be)| game_time >= be.server.state_updating_resumes_at);
        let players = if due { player_snapshots(server, id) } else { Vec::new() };
        let mut random = server.worlds().levels[i].world_ticks.random;
        let mut list = std::mem::take(&mut server.worlds_mut().levels[i].world.vaults);
        list.retain_mut(|(pos, be)| {
            if !server.worlds().levels[i].world.should_tick_block_entity_at(*pos) {
                return true;
            }
            let state = server.worlds().levels[i].world.block_state(*pos);
            if state.block().name() != "minecraft:vault" {
                return false;
            }
            server_tick(server, id, *pos, state, be, &players, &mut random);
            true
        });
        server.worlds_mut().levels[i].world.vaults = list;
        server.worlds_mut().levels[i].world_ticks.random = random;
    }
}

/// `VaultBlock.useItemOn` (`VaultBlock`). Returns true when the action is
/// consumed (`SUCCESS_SERVER`); false is `TRY_WITH_EMPTY_HAND`.
pub fn use_item_on(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, stack: &ItemStack) -> bool {
    if stack.is_empty() {
        return false;
    }
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(pos);
    if vault_state_of(state) != VaultState::Active {
        return false;
    }
    let Some(mut be) = server.level_mut(level).world.vault_mut(pos).map(std::mem::take) else {
        return false;
    };
    let mut random = server.level(level).world_ticks.random;
    try_insert_key(server, eid, hand, level, pos, state, &mut be, stack, &mut random);
    server.level_mut(level).world_ticks.random = random;
    write_back(server, level, pos, &mut be);
    true
}

/// `VaultBlockEntity.Server.tick` (`VaultBlockEntity`) for one vault.
fn server_tick(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: BlockState,
    be: &mut VaultBlockEntity,
    players: &[PlayerSnap],
    random: &mut mc_random::LegacyRandomSource,
) {
    let game_time = server.level(level).world_ticks.game_time();
    let current = vault_state_of(state);
    // `shouldCycleDisplayItem`: every 20 ticks while ACTIVE (`VaultBlockEntity`).
    if game_time % 20 == 0 && current == VaultState::Active {
        cycle_display_item(server, level, pos, current, &be.config, &mut be.shared, random);
    }
    if game_time >= be.server.state_updating_resumes_at {
        // `tryInsertKey` records the key holder at the back of the insertion-ordered reward history.
        // Nearby players cannot own the resulting ejection; in fact the holder is removed from
        // `connected_players` as soon as the key is accepted (VaultBlockEntity).
        let before = match current {
            VaultState::Unlocking | VaultState::Ejecting => ejection_actor(server, be),
            VaultState::Active => step_actor(server, be.shared.connected_players()),
            VaultState::Inactive => None,
        };
        let next = with_step_actor(server, before, |server| {
            tick_and_get_next(server, level, pos, current, be, players, random, game_time)
        });
        if next != current {
            let next_state = with_state(state, next);
            // An entry is for the players now connected.
            let actor = if next == VaultState::Active { step_actor(server, be.shared.connected_players()) } else { before };
            with_step_actor(server, actor, |server| set_vault_state(server, level, pos, state, next_state, be, random));
        }
    }
    if be.server.is_dirty || be.shared.is_dirty {
        // `VaultBlockEntity.setChanged` (chunk save) and, for a shared change,
        // `Level.sendBlockUpdated` (`VaultBlockEntity`).
        server.level_mut(level).world.persist_vault(pos, be);
        if be.shared.is_dirty {
            send_update_packet(server, level, pos, be);
        }
        be.server.is_dirty = false;
        be.shared.is_dirty = false;
    }
}

/// `VaultState.tickAndGetNext` (`VaultState`).
#[allow(clippy::too_many_arguments)]
fn tick_and_get_next(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    current: VaultState,
    be: &mut VaultBlockEntity,
    players: &[PlayerSnap],
    random: &mut mc_random::LegacyRandomSource,
    game_time: i64,
) -> VaultState {
    match current {
        VaultState::Inactive => {
            let range = be.config.activation_range;
            update_state_for_connected_players(be, players, pos, range, game_time)
        }
        VaultState::Active => {
            let range = be.config.deactivation_range;
            update_state_for_connected_players(be, players, pos, range, game_time)
        }
        VaultState::Unlocking => {
            be.server.pause_state_updating_until(game_time + STATE_UPDATE_DELAY_TICKS);
            VaultState::Ejecting
        }
        VaultState::Ejecting => {
            if be.server.items_to_eject().is_empty() {
                be.server.mark_ejection_finished();
                let range = be.config.deactivation_range;
                update_state_for_connected_players(be, players, pos, range, game_time)
            } else {
                let progress = be.server.ejection_progress();
                let item = be.server.pop_next_item_to_eject();
                eject_result_item(server, level, pos, item, progress, random);
                be.shared.set_display_item(be.server.next_item_to_eject());
                be.server.pause_state_updating_until(game_time + STATE_UPDATE_DELAY_TICKS);
                VaultState::Ejecting
            }
        }
    }
}

/// `VaultState.updateStateForConnectedPlayers` (`VaultState`).
fn update_state_for_connected_players(
    be: &mut VaultBlockEntity,
    players: &[PlayerSnap],
    pos: BlockPos,
    range: f64,
    game_time: i64,
) -> VaultState {
    let detected = detect_players(players, pos, range);
    be.shared.update_connected_players(&detected, &be.server);
    be.server.pause_state_updating_until(game_time + STATE_UPDATE_DELAY_TICKS);
    if be.shared.has_connected_players() {
        VaultState::Active
    } else {
        VaultState::Inactive
    }
}

/// `VaultState.onTransition` (`VaultState`) and `setVaultState`
/// (`VaultBlockEntity`): write the block state, then the exit of the
/// old state and the entry of the new one.
#[allow(clippy::too_many_arguments)]
fn set_vault_state(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    old_state: BlockState,
    new_state: BlockState,
    be: &mut VaultBlockEntity,
    random: &mut mc_random::LegacyRandomSource,
) {
    let from = vault_state_of(old_state);
    let to = vault_state_of(new_state);
    server.set_block(level, pos, new_state, beichen_world::update::flags::UPDATE_ALL);
    let ominous = is_ominous(new_state);
    on_exit(server, level, pos, from, be);
    on_enter(server, level, pos, to, be, ominous, random);
}

/// `VaultState.onExit` (`VaultState`): only EJECTING has one.
fn on_exit(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, state: VaultState, be: &VaultBlockEntity) {
    if state == VaultState::Ejecting {
        // The close sound belongs to the key holder even if a different player
        // keeps the vault active and causes the subsequent activation effect.
        crate::entities::broadcast_actor_sound(
            server, level, "minecraft:block.vault.close_shutter", center(pos), BLOCKS_SOURCE, 1.0, 1.0,
            ejection_actor(server, be),
        );
    }
}

fn ejection_actor(server: &beichen_state::ServerState, be: &VaultBlockEntity) -> Option<i32> {
    step_actor(server, be.server.rewarded_players().last())
}

/// `VaultState.onEnter` overrides (`VaultState`).
fn on_enter(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: VaultState,
    be: &mut VaultBlockEntity,
    ominous: bool,
    random: &mut mc_random::LegacyRandomSource,
) {
    let ominous_flag = ominous as i32;
    match state {
        VaultState::Inactive => {
            be.shared.set_display_item(beichen_world::items_nbt::empty_stack());
            server.broadcast_level_event_at(level, 3016, pos, ominous_flag);
        }
        VaultState::Active => {
            if !be.shared.has_display_item() {
                cycle_display_item(server, level, pos, state, &be.config, &mut be.shared, random);
            }
            // `ACTIVE.onEnter` (`VaultState`) — the display a freshly
            // activated vault shows on clients that already have its shared tag
            // read (the entry write above), independent of the 20-tick cycle.
            be.shared.is_dirty = true;
            server.broadcast_level_event_at(level, 3015, pos, ominous_flag);
        }
        VaultState::Unlocking => {
            play(server, level, pos, "minecraft:block.vault.insert_item", 1.0, 1.0);
        }
        VaultState::Ejecting => {
            play(server, level, pos, "minecraft:block.vault.open_shutter", 1.0, 1.0);
        }
    }
}

/// `VaultBlockEntity.Server.cycleDisplayItemFromLootTable` (`VaultBlockEntity`).
fn cycle_display_item(
    server: &mut beichen_state::ServerState,
    _level: LevelId,
    pos: BlockPos,
    state: VaultState,
    config: &VaultConfig,
    shared: &mut VaultSharedData,
    random: &mut mc_random::LegacyRandomSource,
) {
    if !can_eject_reward(config, state) {
        shared.set_display_item(beichen_world::items_nbt::empty_stack());
        return;
    }
    let table = config
        .override_loot_table_to_display
        .as_deref()
        .unwrap_or(&config.loot_table);
    let display = random_display_item(server, pos, table, random);
    shared.set_display_item(display);
}

/// `getRandomDisplayItemFromLootTable` (`VaultBlockEntity`): the table
/// rolled with the VAULT context, then `Util.getRandom(results, random)`.
fn random_display_item(
    server: &beichen_state::ServerState,
    pos: BlockPos,
    table: &str,
    random: &mut mc_random::LegacyRandomSource,
) -> ItemStack {
    let empty = beichen_world::items_nbt::empty_stack();
    let tables = &server.core().loot_tables;
    let Some(loot) = tables.get(table) else { return empty };
    let ctx = mc_loot::LootContext {
        origin: Some(center_array(pos)),
        item_modifiers: Some(&server.core().item_modifiers),
        predicates: Some(&server.core().predicates),
        raining: Some(server.core().weather_rain),
        thundering: Some(server.core().weather_thunder),
        ..Default::default()
    };
    let mut rng = LegacyLoot(random);
    let results = mc_loot::eval_table_with_tables_and_enchantments(
        loot,
        &ctx,
        Some(tables),
        &server.core().enchantments,
        &mut rng,
    );
    if results.is_empty() {
        return empty;
    }
    let idx = random.next_int_bound(results.len() as i32) as usize;
    results[idx].clone()
}

/// `VaultBlockEntity.Server.tryInsertKey` (`VaultBlockEntity`).
#[allow(clippy::too_many_arguments)]
fn try_insert_key(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    level: LevelId,
    pos: BlockPos,
    state: BlockState,
    be: &mut VaultBlockEntity,
    stack: &ItemStack,
    random: &mut mc_random::LegacyRandomSource,
) {
    let vault_state = vault_state_of(state);
    if !can_eject_reward(&be.config, vault_state) {
        return;
    }
    let game_time = server.level(level).world_ticks.game_time();
    if !is_valid_to_insert(&be.config, stack) {
        play_insert_fail(server, level, pos, be, game_time, "minecraft:block.vault.insert_item_fail");
        return;
    }
    let Some(player) = player_snapshot(server, eid) else { return };
    if be.server.has_rewarded_player(&player.uuid) {
        play_insert_fail(server, level, pos, be, game_time, "minecraft:block.vault.reject_rewarded_player");
        return;
    }
    let items = resolve_items_to_eject(server, level, eid, &be.config, pos, stack);
    if items.is_empty() {
        return;
    }
    // `player.awardStat(Stats.ITEM_USED.get(stackToInsert.getItem()))` (`VaultBlockEntity`),
    // before the consume, inside the non-empty-eject branch.
    crate::statistics::award_item_used(server, eid, stack.item.name());
    // `stackToInsert.consume(config.keyItem().getCount(), player)`.
    for _ in 0..be.config.key_item.count.max(0) {
        crate::items::consume_one(server, eid, hand);
    }
    unlock(server, level, pos, state, be, items, random, game_time);
    be.server.add_rewarded_player(player.uuid);
    let players = player_snapshots(server, level);
    let detected = detect_players(&players, pos, be.config.deactivation_range);
    be.shared.update_connected_players(&detected, &be.server);
}

/// `VaultBlockEntity.Server.unlock` (`VaultBlockEntity`).
#[allow(clippy::too_many_arguments)]
fn unlock(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: BlockState,
    be: &mut VaultBlockEntity,
    items: Vec<ItemStack>,
    random: &mut mc_random::LegacyRandomSource,
    game_time: i64,
) {
    be.server.set_items_to_eject(items);
    be.shared.set_display_item(be.server.next_item_to_eject());
    be.server.pause_state_updating_until(game_time + UNLOCKING_DELAY_TICKS);
    let next = with_state(state, VaultState::Unlocking);
    set_vault_state(server, level, pos, state, next, be, random);
}

/// `VaultBlockEntity.Server.resolveItemsToEject` (`VaultBlockEntity`):
/// `LootParams` with ORIGIN, the player's luck, THIS_ENTITY and TOOL (the inserted key).
fn resolve_items_to_eject(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    eid: i32,
    config: &VaultConfig,
    pos: BlockPos,
    stack: &ItemStack,
) -> Vec<ItemStack> {
    let tables = server.core().loot_tables.clone();
    let Some(loot) = tables.get(&config.loot_table) else { return Vec::new() };
    let player_info = mc_loot::EntityInfo {
        type_name: Some("minecraft:player"),
        ..Default::default()
    };
    let sequence = tables.named_random_sequence(&config.loot_table);
    let luck = player_luck(server, eid);
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let mut stream = server.take_loot_stream(level, sequence.as_deref());
    let ctx = mc_loot::LootContext {
        origin: Some(center_array(pos)),
        luck,
        this_entity: Some(&player_info),
        tool: Some(stack),
        item_modifiers: Some(&server.core().item_modifiers),
        predicates: Some(&server.core().predicates),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    let mut drops = mc_loot::eval_table_with_tables_and_enchantments(
        loot,
        &ctx,
        Some(&tables),
        &server.core().enchantments,
        &mut stream.rng(),
    );
    server.put_loot_stream(level, stream);
    crate::chest_loot::dispatch_loot_hook(server, &config.loot_table, Some(eid), Some(stack), &mut drops);
    drops
}

/// `VaultBlockEntity.Server.playInsertFailSound` (`VaultBlockEntity`).
fn play_insert_fail(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    be: &mut VaultBlockEntity,
    game_time: i64,
    sound: &str,
) {
    if game_time >= be.server.last_insert_fail_timestamp + INSERT_FAIL_SOUND_BUFFER_TICKS {
        play(server, level, pos, sound, 1.0, 1.0);
        be.server.last_insert_fail_timestamp = game_time;
    }
}

/// `DefaultDispenseItemBehavior.spawnItem(level, stack, 2, Direction.UP, bottomCenter.relative(UP, 1.2))`
/// (`VaultState`, `DefaultDispenseItemBehavior`), then the
/// eject level event and sound.
fn eject_result_item(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    stack: ItemStack,
    progress: f32,
    random: &mut mc_random::LegacyRandomSource,
) {
    let c = center(pos);
    let feet = Vec3::new(c.x, c.y + LIGHT_BELOW_SHUTTER - 0.125, c.z);
    // `level.getRandom()` draws in `spawnItem` order: pow, then triangle x, y, z.
    let pow = random.next_double() * 0.1 + 0.2;
    let accuracy = 0.0172275 * 2.0;
    let vx = triangle(random, 0.0 * pow, accuracy);
    let vy = triangle(random, 0.2, accuracy);
    let vz = triangle(random, 0.0 * pow, accuracy);
    crate::entities::spawn_item_entity_exact_with_delay(
        server,
        level,
        feet,
        Vec3::new(vx, vy, vz),
        stack,
        0,
    );
    server.broadcast_level_event_at(level, 3017, pos, 0);
    let pitch = 0.8 + 0.4 * progress;
    play(server, level, pos, "minecraft:block.vault.eject_item", 1.0, pitch);
}

/// `RandomSource.triangle(mean, spread)` (`RandomSource`).
fn triangle(random: &mut mc_random::LegacyRandomSource, mean: f64, spread: f64) -> f64 {
    mean + spread * (random.next_double() - random.next_double())
}

/// `VaultState.canEjectReward`-equivalent: `VaultBlockEntity.Server.canEjectReward`
/// (`VaultBlockEntity`): a key is configured and the vault is not inactive.
fn can_eject_reward(config: &VaultConfig, state: VaultState) -> bool {
    !config.key_item.is_empty() && state != VaultState::Inactive
}

/// `VaultBlockEntity.Server.isValidToInsert` (`VaultBlockEntity`).
fn is_valid_to_insert(config: &VaultConfig, stack: &ItemStack) -> bool {
    same_item_same_components(stack, &config.key_item) && stack.count >= config.key_item.count
}

/// `PlayerDetector.INCLUDING_CREATIVE_PLAYERS` (`PlayerDetector`) with
/// `SELECT_FROM_LEVEL`: non-spectators whose block position is `closerThan(pos, range)`.
/// The box test rejects most players before the squared-distance test.
fn detect_players(players: &[PlayerSnap], pos: BlockPos, range: f64) -> Vec<Uuid> {
    let r2 = range * range;
    players
        .iter()
        .filter(|p| !p.spectator)
        .filter(|p| {
            let dx = (p.block.x - pos.x) as f64;
            let dy = (p.block.y - pos.y) as f64;
            let dz = (p.block.z - pos.z) as f64;
            dx.abs() < range && dy.abs() < range && dz.abs() < range && dx * dx + dy * dy + dz * dz < r2
        })
        .map(|p| p.uuid)
        .collect()
}

fn player_snapshots(server: &beichen_state::ServerState, level: LevelId) -> Vec<PlayerSnap> {
    server
        .players().players
        .values()
        .filter(|p| p.level == level)
        .map(snap)
        .collect()
}

fn player_snapshot(server: &beichen_state::ServerState, eid: i32) -> Option<PlayerSnap> {
    server.players().players.get(&eid).map(snap)
}

fn snap(p: &beichen_player::Player) -> PlayerSnap {
    PlayerSnap {
        uuid: p.identity.uuid,
        block: BlockPos::new(
            p.pos.x.floor() as i32,
            p.pos.y.floor() as i32,
            p.pos.z.floor() as i32,
        ),
        spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
    }
}

/// `Player.getLuck()`: the luck attribute (base 0).
fn player_luck(server: &mut beichen_state::ServerState, eid: i32) -> f32 {
    server
        .players_mut().players
        .get_mut(&eid)
        .map(|p| p.attributes.value("luck") as f32)
        .unwrap_or(0.0)
}

/// `ClientboundBlockEntityDataPacket` for the shared data (`VaultBlockEntity.getUpdateTag`).
fn send_update_packet(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, be: &VaultBlockEntity) {
    server.broadcast_block_entity( level, pos, be.update_tag());
}

/// `level.playSound(null, pos, sound, BLOCKS, volume, pitch)` at the block centre.
fn play(server: &beichen_state::ServerState, _level: LevelId, pos: BlockPos, sound: &str, volume: f32, pitch: f32) {
    let c = center(pos);
    crate::entities::broadcast_sound(server, _level, sound, c, BLOCKS_SOURCE, volume, pitch);
}

/// Write the taken-out vault back into its list slot and persist its compound.
fn write_back(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, be: &mut VaultBlockEntity) {
    let world = &mut server.level_mut(level).world;
    if let Some(slot) = world.vault_mut(pos) {
        *slot = be.clone();
    }
    world.persist_vault(pos, be);
    if be.shared.is_dirty {
        send_update_packet(server, level, pos, be);
        be.shared.is_dirty = false;
    }
    be.server.is_dirty = false;
}

fn vault_state_of(state: BlockState) -> VaultState {
    prop(state, "vault_state")
        .and_then(VaultState::from_name)
        .unwrap_or(VaultState::Inactive)
}

fn is_ominous(state: BlockState) -> bool {
    prop(state, "ominous") == Some("true")
}

fn with_state(state: BlockState, next: VaultState) -> BlockState {
    set(state, "vault_state", next.name())
}

fn center(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
}

/// `Vec3.atCenterOf(pos)` as the `[f64; 3]` the loot context stores.
fn center_array(pos: BlockPos) -> [f64; 3] {
    let c = center(pos);
    [c.x, c.y, c.z]
}

/// `LootRng` over the level's legacy stream, the draws `Util.getRandom` and the table
/// evaluation make from `level.getRandom()`.
struct LegacyLoot<'a>(&'a mut mc_random::LegacyRandomSource);

impl mc_loot::LootRng for LegacyLoot<'_> {
    fn next_f32(&mut self) -> f32 {
        self.0.next_float()
    }
    fn next_i32(&mut self, bound: i32) -> i32 {
        if bound <= 0 { 0 } else { self.0.next_int_bound(bound) }
    }
    fn next_bool(&mut self) -> bool {
        self.0.next_boolean()
    }
}
