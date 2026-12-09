//! `RandomizableContainer.unpackLootTable` (`RandomizableContainer`)
//! and `ContainerEntity.unpackChestVehicleLootTable`
//! (`ContainerEntity`) for the hosts the server drives.
//!
//! Vanilla never generates container loot when the chunk is built: worldgen
//! stores `LootTable` + `LootTableSeed` on the block entity
//! (`StructurePiece.createChest` → `setLootBlockEntity`) and the first access
//! rolls it. The roll happens on
//! - `RandomizableContainerBlockEntity.createMenu` (with the player, which
//!   fires `CriteriaTriggers.GENERATE_LOOT`),
//! - `getItem`/`removeItem`/`setItem`/`isEmpty` (with a `null` player — the
//!   hopper/dispenser/comparator/`dropContents` path),
//! - and the same two shapes for chest minecarts and chest boats.
//!
//! The roll is `LootTable.fill`: evaluate the table with the `CHEST` context
//! (origin = block centre, `this_entity` = the opening player, luck from the
//! player), then distribute the stacks over the empty slots in vanilla's RNG
//! order (`mc_loot::fill_table`). The pending table is cleared before the
//! fill, exactly like `unpackLootTable`'s `setLootTable(null)`.
//!
//! A non-zero `LootTableSeed` rolls on `RandomSource.create(seed)`
//! (`LootContext`); a zero seed uses the level's gameplay stream
//! (`LootTable.RANDOMIZE_SEED`, the port's analogue of `level.random`).

use crate::host::WorldOps as _;
use std::cell::RefCell;

use beichen_world::access::LootStreamRng;
use beichen_world::items_nbt;
use mc_data::math::BlockPos;
use mc_loot::{ExplorationMap, ExplorerMaps, LootContext, LootRng, LootTables};
use mc_protocol::item::ItemStack;
use mc_random::RandomSource;

use crate::advancements;
use crate::brushable::VanillaRng;
use crate::maps::explorer::TraderExplorer;
use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;
use beichen_state::misc_state::SoundSource;

/// `LootTable.RANDOMIZE_SEED` (`LootTable`).
pub const RANDOMIZE_SEED: i64 = 0;

/// The block entity container size for a block that carries one
/// (`BaseContainerBlockEntity.getContainerSize` per subclass).
pub fn container_size(name: &str) -> Option<usize> {
    match name {
        "minecraft:barrel" => Some(27),
        "minecraft:dispenser" | "minecraft:dropper" => Some(9),
        "minecraft:hopper" => Some(5),
        "minecraft:crafter" => Some(9),
        other if beichen_world::blocks::misc::is_chest_family(other) => Some(27),
        other if beichen_world::shulker::is_shulker_box(other) => Some(27),
        _ => None,
    }
}

/// `RandomizableContainer.canOpen` (`RandomizableContainerBlockEntity`):
/// a spectator cannot open a container that still has a loot table.
pub fn can_open_pending(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, player_id: i32) -> bool {
    let pending = server
        .level(level)
        .world
        .block_entity(pos)
        .and_then(items_nbt::pending_loot_table)
        .is_some();
    if !pending {
        return true;
    }
    server
        .players().players
        .get(&player_id)
        .is_none_or(|p| p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
}

/// `BaseContainerBlockEntity.canOpen` (`BaseContainerBlockEntity`) over the
/// `LockCode` tag (`LockCode.canUnlock`, `LockCode`): a spectator always opens;
/// an absent lock opens; otherwise the main-hand stack must match the lock.
///
/// `LockCode.CODEC` is an `ItemPredicate` in 26.2 and `fromTag` falls back to `NO_LOCK`
/// when the tag does not decode (`LockCode`), so a `Lock` string that is not an
/// item id leaves the container open — the legacy plain-string locks other plugins write
/// (Meetups' grave chests store the owner uuid there) keep their current behaviour.
pub fn lock_allows(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos, player_id: i32) -> bool {
    let Some(be) = server.level(level).world.block_entity(pos) else { return true };
    let Some(lock) = be.get_str("Lock").filter(|l| !l.is_empty()) else { return true };
    let Some(p) = server.players().players.get(&player_id) else { return true };
    if p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
        return true;
    }
    let Some(item) = mc_data::item::Item::from_name(lock) else { return true };
    p.inventory.main_hand().0.as_ref().is_some_and(|s| s.item == item)
}

/// `BaseContainerBlockEntity.sendChestLockedNotifications`
/// (`BaseContainerBlockEntity`): the `container.isLocked` overlay plus the
/// `block.chest.locked` sound broadcast at the block centre — withheld from spectators.
///
/// Vanilla guards the sound in `RandomizableContainerBlockEntity.createMenu`
/// (`if (!player.isSpectator())`) but not in the base helper or in
/// `ChestBlock`'s merged provider (`ChestBlock`), so a spectator's right-click
/// on a locked chest reaches `playSound` there. `SpectatorLootContainerListener`
/// (`SpectatorLootContainerListener`, 2.3.117-B) closes that hole by denying the
/// use of a lootable container that still reports a loot table; this helper applies the same
/// rule to every container arm the port owns: a spectator never hears the broadcast, a
/// non-spectator does.
pub fn notify_chest_locked(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, player_id: i32) {
    if server
        .players().players
        .get(&player_id)
        .is_none_or(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR)
    {
        return;
    }
    let name = server.level(level).world.block_state(pos).block().name().to_string();
    let display = mc_protocol::text::Text::translatable(container_title_key(&name));
    if let Some(p) = server.players().players.get(&player_id) {
        p.conn.send(
            mc_protocol::packets::play_clientbound_ui::SetActionBarText::ID,
            &mc_protocol::packets::play_clientbound_ui::SetActionBarText {
                text: mc_protocol::text::Text::translatable_with(
                    "container.isLocked",
                    vec![display],
                ),
            },
        );
    }
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:block.chest.locked",
        mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
        SoundSource::Blocks, // `SoundSource.BLOCKS` (`SoundSource`).
        1.0,
        1.0,
    );
}

/// `getDisplayName()`'s translation key for a container block (`container.chest`,
/// `container.barrel`, … — the titles the respective menu providers pass to
/// `sendChestLockedNotifications`).
fn container_title_key(block: &str) -> &'static str {
    match block {
        "minecraft:barrel" => "container.barrel",
        "minecraft:hopper" => "container.hopper",
        "minecraft:dispenser" => "container.dispenser",
        "minecraft:dropper" => "container.dropper",
        "minecraft:crafter" => "container.crafter",
        other if beichen_world::shulker::is_shulker_box(other) => "container.shulkerBox",
        _ => "container.chest",
    }
}

/// `RandomizableContainerBlockEntity.canOpen` + `createMenu`
/// (`RandomizableContainerBlockEntity`), `BaseContainerBlockEntity.canOpen`
///  and `ChestBlock`'s merged provider (`ChestBlock`) as one gate.
///
/// Vanilla notifies on two refusals: a `LockCode` mismatch (every container shape) and a
/// single `createMenu` refusal for a non-spectator; `ChestBlock`'s double-chest
/// provider notifies unconditionally, which is the one path where a *spectator* right-click
/// on a still-lootable container broadcasts `block.chest.locked` to everyone nearby.
/// [`notify_chest_locked`] withholds it from spectators — `SpectatorLootContainerListener`
/// (`SpectatorLootContainerListener`, 2.3.117-B).
/// Send vanilla's `container.spectatorCantOpen` overlay text when a spectator
/// clicks an ungenerated loot container.
pub fn notify_spectator_cant_open(server: &beichen_state::ServerState, player_id: i32) {
    if let Some(p) = server.players().players.get(&player_id)
        && p.gamemode == beichen_player::GAMEMODE_SPECTATOR
    {
        p.conn.send(
            mc_protocol::packets::play_clientbound_ui::SetActionBarText::ID,
            &mc_protocol::packets::play_clientbound_ui::SetActionBarText {
                text: mc_protocol::text::Text::translatable("container.spectatorCantOpen"),
            },
        );
    }
}

pub fn can_open_container(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, player_id: i32) -> bool {
    if !lock_allows(server, level, pos, player_id) {
        notify_chest_locked(server, level, pos, player_id);
        return false;
    }
    if !can_open_pending(server, level, pos, player_id) {
        notify_spectator_cant_open(server, player_id);
        notify_chest_locked(server, level, pos, player_id);
        return false;
    }
    true
}

/// The pending `(LootTable, LootTableSeed)` at `pos`.
pub fn pending(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<(String, i64)> {
    server
        .level(level)
        .world
        .block_entity(pos)
        .and_then(items_nbt::pending_loot_table)
}

/// `RandomizableContainer.unpackLootTable`: roll the pending table
/// into the block entity's empty slots and clear it.
///
/// `player_id` is the opening player (`createMenu`) — `None` is vanilla's
/// `unpackLootTable(null)` from an item access. Returns whether a table was
/// pending.
pub fn unpack_loot_table(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    player_id: Option<i32>,
) -> bool {
    // Cheap gates first: most broken blocks are not containers, and most
    // containers have no pending table (one NBT key probe).
    let state = server.level(level).world.block_state(pos);
    let Some(size) = container_size(state.block().name()) else {
        return false;
    };
    let Some(be) = server.level(level).world.block_entity(pos).cloned() else {
        return false;
    };
    let Some((table, seed)) = items_nbt::pending_loot_table(&be) else {
        return false;
    };
    // `CriteriaTriggers.GENERATE_LOOT.trigger(player, key)` —
    // before the table is cleared.
    if let Some(eid) = player_id {
        advancements::trigger(
            server,
            eid,
            &mc_advancements::Event::GeneratedContainerLoot { table: &table },
        );
    }
    let mut slots = items_nbt::items_from_be(&be, size);
    // `LootTable.fill` writes every generated stack through `Container.setItem` (`LootTable`),
    // and a crafter's `setItem` re-enables the slot it is given (`CrafterBlockEntity`), so the
    // slots that were empty before the fill are the ones it may re-enable.
    let was_empty: Vec<bool> = if state.block().name() == "minecraft:crafter" {
        slots.iter().map(|s| s.is_empty()).collect()
    } else {
        Vec::new()
    };
    let origin = [pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5];
    let info = player_id.and_then(|eid| server.player_entity_info( eid));
    let luck = player_id
        .and_then(|eid| server.players_mut().players.get_mut(&eid))
        .map(|p| p.attributes.value("luck") as f32)
        .unwrap_or(0.0);
    fill_pending(server, level, origin, &table, seed, info.as_ref(), luck, &mut slots);
    // `setLootTable(null)` + `ContainerHelper.saveAllItems` on the
    // next save: the block entity now owns plain `Items`.
    let mut be = be;
    items_nbt::clear_loot_table(&mut be);
    be.insert(
        "Items",
        mc_nbt::Tag::List(items_nbt::items_to_be(&slots)),
    );
    if !was_empty.is_empty() {
        let mut disabled = items_nbt::crafter_disabled_slots(&be);
        let mut any = false;
        for (slot, was_empty) in was_empty.iter().enumerate() {
            if *was_empty && !slots[slot].is_empty() && disabled.get(slot).copied().unwrap_or(false) {
                disabled[slot] = false;
                any = true;
            }
        }
        if any {
            items_nbt::set_crafter_disabled_slots(&mut be, &disabled);
        }
    }
    server.level_mut(level).world.set_block_entity(pos, be);
    // `World::set_block_entity` → `reload_block_entity` reloads the live `ShulkerBoxBlockEntity.itemStacks`
    // from the filled compound, so the open menu and the command reads see the roll.
    //
    // `BaseContainerBlockEntity.setItem` → `setChanged` pulses the comparators
    // (`BlockEntity`) and `CrafterBlockEntity.setItem` re-enables the slot it
    // writes, both already applied above; `HopperBlockEntity.setItem` overrides the base and never calls
    // `setChanged` (`HopperBlockEntity`), so a fill into a pending hopper must not pulse.
    if state.block().name() != "minecraft:hopper" {
        beichen_world::behavior::block_entity_changed(&mut server.level_ctx(level), pos);
    }
    true
}

/// The entity-host analogue of [`pending`] / [`can_open_pending`]:
/// `ContainerEntity`'s pending `(LootTable, LootTableSeed)`.
pub fn entity_pending(server: &beichen_state::ServerState, eid: i32) -> Option<(String, i64)> {
    let e = server.entity_of(eid)?;
    match &e.data {
        beichen_player::entity::store::EntData::Boat(b) => b.loot_table.clone().map(|t| (t, b.loot_table_seed)),
        beichen_player::entity::store::EntData::Minecart(c) => {
            c.loot_table.clone().map(|t| (t, c.loot_table_seed))
        }
        _ => None,
    }
}

/// `createMenu`'s spectator gate for chest vehicles
/// (`AbstractMinecartContainer`, `AbstractChestBoat`):
/// a spectator cannot open a container that still has a loot table.
pub fn can_open_pending_entity(server: &beichen_state::ServerState, eid: i32, player_id: i32) -> bool {
    if entity_pending(server, eid).is_none() {
        return true;
    }
    server
        .players().players
        .get(&player_id)
        .is_none_or(|p| p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
}

/// The pending table plus the unpack inputs: `(level, origin, table, seed,
/// container size)`. `None` for a non-container or a container with no
/// pending table.
fn entity_pending_data(
    server: &beichen_state::ServerState,
    eid: i32,
) -> Option<(LevelId, [f64; 3], String, i64, usize)> {
    let e = server.entity_of(eid)?;
    let (table, seed, size) = match &e.data {
        beichen_player::entity::store::EntData::Boat(b) if b.is_chest() => {
            (b.loot_table.clone()?, b.loot_table_seed, b.items.len())
        }
        beichen_player::entity::store::EntData::Minecart(c) if c.is_container() => {
            (c.loot_table.clone()?, c.loot_table_seed, c.items.len())
        }
        _ => return None,
    };
    let origin = e.feet_pos();
    Some((e.level, [origin.x, origin.y, origin.z], table, seed, size))
}

/// `ContainerEntity.unpackChestVehicleLootTable`
/// (`ContainerEntity`): roll the chest minecart's / chest
/// boat's pending table into its empty slots and clear it.
///
/// `player_id` is the opening player (`createMenu`, which fires
/// `CriteriaTriggers.GENERATE_LOOT`); `None` is the item-access /
/// `dropContents` path. Returns whether a table was pending.
pub fn unpack_entity_loot_table(server: &mut beichen_state::ServerState, eid: i32, player_id: Option<i32>) -> bool {
    let Some((level, origin, table, seed, size)) = entity_pending_data(server, eid) else {
        return false;
    };
    // `CriteriaTriggers.GENERATE_LOOT.trigger(player, key)`
    // (`ContainerEntity`) — before the table is cleared.
    if let Some(pid) = player_id {
        advancements::trigger(
            server,
            pid,
            &mc_advancements::Event::GeneratedContainerLoot { table: &table },
        );
    }
    let info = player_id.and_then(|pid| server.player_entity_info( pid));
    let luck = player_id
        .and_then(|pid| server.players_mut().players.get_mut(&pid))
        .map(|p| p.attributes.value("luck") as f32)
        .unwrap_or(0.0);
    let mut slots = vec![items_nbt::empty_stack(); size];
    fill_pending(server, level, origin, &table, seed, info.as_ref(), luck, &mut slots);
    // `setContainerLootTable(null)` + `ContainerHelper.saveAllItems`
    // on the next save: the entity now owns plain `Items`.
    if let Some(e) = server.entity_of_mut(eid) {
        match &mut e.data {
            beichen_player::entity::store::EntData::Boat(b) if b.is_chest() => {
                b.loot_table = None;
                b.items = slots;
            }
            beichen_player::entity::store::EntData::Minecart(c) if c.is_container() => {
                c.loot_table = None;
                c.items = slots;
            }
            _ => {}
        }
    }
    true
}

/// `ContainerEntity.chestVehicleDestroyed` → `Containers.dropContents`
/// (`ContainerEntity`, the `remove(RemovalReason.shouldDestroy)`
/// half at `AbstractMinecartContainer` / `AbstractChestBoat
///  Java`): unpack the pending table and spill every non-empty stack
/// at the entity. Used by `/kill` (vanilla `Entity.kill` → `remove(KILLED)`);
/// the hurt/destroy paths drop their own contents.
pub fn drop_entity_contents(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    unpack_entity_loot_table(server, eid, None);
    let Some((level, pos)) = server.entity_of(eid).map(|e| (e.level, e.feet_pos())) else {
        return false;
    };
    let items: Vec<ItemStack> = match server.entity_of(eid).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Boat(b)) if b.is_chest() => b
            .items
            .iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect(),
        Some(beichen_player::entity::store::EntData::Minecart(c)) if c.is_container() => c
            .items
            .iter()
            .filter(|s| !s.is_empty())
            .cloned()
            .collect(),
        _ => return false,
    };
    // `Containers.dropContents(level, entity, container)` (`ContainerEntity`).
    for stack in items {
        crate::entities::drop_container_stack(server, level, pos, stack);
    }
    true
}

/// The unpack half shared by the block hosts and the entity hosts: evaluate
/// `table` (seed `0` = the level stream) and fill `slots`.
#[allow(clippy::too_many_arguments)]
pub fn fill_pending(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    origin: [f64; 3],
    table: &str,
    seed: i64,
    info: Option<&mc_loot::EntityInfo<'_>>,
    luck: f32,
    slots: &mut [ItemStack],
) {
    let tables = server.core().loot_tables.clone();
    let Some(def) = tables.get(table) else {
        tracing::warn!("container loot {table}: table not found");
        return;
    };
    let mut seeded = RandomSource::create(seed);
    // An unseeded roll takes the table's stream (`LootContext.Builder.create`, `LootContext`): its named
    // `random_sequence` when it has one, else the level random. The stream is taken before the explorer borrows the server.
    let sequence = tables.named_random_sequence(table).filter(|_| seed == RANDOMIZE_SEED);
    let mut stream = (seed == RANDOMIZE_SEED).then(|| server.take_loot_stream(level, sequence.as_deref()));
    // Cheap Arc clones taken before `explorer` borrows the server.
    let enchantments = server.core().enchantments.clone();
    let modifiers = server.core().item_modifiers.clone();
    let predicates = server.core().predicates.clone();
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    // The level's environment lookup (`LootContext.getLevel()`): the dimension layer of this level.
    let dimension = server.level(level).dimension_name.clone();
    let environment = crate::loot_environment::DimensionAttributes { dimension: &dimension };
    {
        let mut rng = match stream.as_mut() {
            Some(stream) => PendingRng::Stream(stream.rng()),
            None => PendingRng::Seeded(VanillaRng(&mut seeded)),
        };
        // `ExplorationMapFunction.run` needs the level (`findNearestMapStructure`
        // + `MapItem.create`): the `ORIGIN` is the container, not a trader.
        let explorer = RefCell::new(TraderExplorer {
            server,
            level,
            origin,
            source: crate::maps::explorer::ExplorerMapSource::LootTable,
        });
        let make = |spec: &ExplorationMap, item| explorer.borrow_mut().explorer_map(spec, item);
        let ctx = LootContext {
            origin: Some(origin),
            environment: Some(&environment),
            this_entity: info,
            luck,
            exploration_map: Some(&make),
            item_modifiers: Some(&modifiers),
            predicates: Some(&predicates),
            raining: Some(raining),
            thundering: Some(thundering),
            day_time: Some(day_time),
            ..Default::default()
        };
        tables.fill_table_with_enchantments(def, &ctx, &enchantments, &mut rng, slots);
    }
    if let Some(stream) = stream {
        server.put_loot_stream(level, stream);
    }
}

/// The two RNG shapes `LootContext.getRandom()` can hand out: a seeded
/// `LegacyRandomSource` for a non-zero `LootTableSeed` (`LootContext
///  Java`) or the table's stream (its named `random_sequence`, else the level random:
/// `LootContext.Builder.create`, `LootContext`).
enum PendingRng<'a> {
    Seeded(VanillaRng<'a>),
    Stream(LootStreamRng<'a>),
}

impl LootRng for PendingRng<'_> {
    fn next_f32(&mut self) -> f32 {
        match self {
            PendingRng::Seeded(rng) => rng.next_f32(),
            PendingRng::Stream(rng) => LootRng::next_f32(rng),
        }
    }
    fn next_i32(&mut self, bound: i32) -> i32 {
        match self {
            PendingRng::Seeded(rng) => rng.next_i32(bound),
            PendingRng::Stream(rng) => LootRng::next_i32(rng, bound),
        }
    }
    fn next_bool(&mut self) -> bool {
        match self {
            PendingRng::Seeded(rng) => rng.next_bool(),
            PendingRng::Stream(rng) => LootRng::next_bool(rng),
        }
    }
}

/// `dropContents` over a block entity that still has a pending table
/// (`RandomizableContainerBlockEntity.getItem` → `unpackLootTable(null)`).
/// Used by the generic destruction path, which has no player (so no
/// `GENERATE_LOOT` and no explorer map resolution — `LevelCtx` cannot borrow
/// the map registry). Returns every slot, including empty ones: the spill's
/// RNG advances for each slot (`Containers`).
#[allow(clippy::too_many_arguments)]
pub fn unpack_for_drop(
    level: &beichen_world::state::World,
    rng: &mut impl LootRng,
    pos: BlockPos,
    size: usize,
    tables: &LootTables,
    enchantments: &mc_rules::enchant::Enchantments,
    modifiers: &beichen_state::item_modifier_library::ItemModifierLibrary,
    predicates: &beichen_state::predicate_library::PredicateLibrary,
    raining: bool,
    thundering: bool,
    day_time: i64,
) -> Option<Vec<ItemStack>> {
    let be = level.block_entity(pos)?;
    let (table, seed) = items_nbt::pending_loot_table(be)?;
    let mut slots = items_nbt::items_from_be(be, size);
    let Some(def) = tables.get(&table) else {
        tracing::warn!("container loot {table}: table not found");
        return Some(slots);
    };
    let ctx = LootContext {
        origin: Some([pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5]),
        item_modifiers: Some(modifiers),
        predicates: Some(predicates),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    if seed != RANDOMIZE_SEED {
        let mut seeded = RandomSource::create(seed);
        tables.fill_table_with_enchantments(def, &ctx, enchantments, &mut VanillaRng(&mut seeded), &mut slots);
    } else {
        tables.fill_table_with_enchantments(def, &ctx, enchantments, rng, &mut slots);
    }
    Some(slots)
}
