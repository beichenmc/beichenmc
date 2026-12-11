//! Decorated pot host — `DecoratedPotBlock` (`DecoratedPotBlock`, 26.2) over the
//! block entity in `beichen_world::decorated_pot`.
//!
//! - `useItemOn` (`DecoratedPotBlock` `useItemOn`): a stack that fits the held one
//!   (or an empty pot) goes in. The pot wobbles POSITIVE, one is consumed from the hand
//!   (`consumeAndReturn(1, player)`), the count grows, and the insert sound plays at the
//!   fill pitch. Anything else is `TRY_WITH_EMPTY_HAND`: `false`, so the dispatcher runs
//!   `use_without_item`.
//! - `useWithoutItem`: the insert-fail sound, a NEGATIVE wobble and the game event.
//! - `playerWillDestroy`: a tool in `#breaks_decorated_pots` cracks the pot (`setBlock`
//!   flags 260) unless it has silk touch (`#prevents_decorated_pot_shattering`); the break
//!   then drops sherds (the `cracked` branch of `decorated_pot.json`), not the pot item.
//!
//! Not modelled: `onProjectileHit` (the port has no projectile block-hit path), the
//! `ITEM_USED` stat, the `DUST_PLUME` particles.

use beichen_world::LevelAccess as _;
use crate::host::WorldOps as _;
use beichen_world::decorated_pot::{WobbleStyle, EVENT_POT_WOBBLES};
use beichen_world::game_event::{GameEvent, GameEventCtx};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use crate::brushable::VanillaRng;
use beichen_state::level::LevelId;

/// `SoundSource.BLOCKS` (`broadcast_sound`'s `source`, as the lectern host passes it).
const SOURCE_BLOCKS: beichen_state::misc_state::SoundSource =
    beichen_state::misc_state::SoundSource::Blocks;

fn center(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
}

/// `DecoratedPotBlock.useItemOn`. `true` when the click is consumed; `false` is
/// `TRY_WITH_EMPTY_HAND` (or a pass when there is no pot).
pub fn use_item_on(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, stack: &ItemStack) -> bool {
    let level = server.player_level(eid);
    if stack.is_empty() {
        return false;
    }
    unpack_loot_table(server, level, pos);
    let Some(pot) = server.level(level).world.decorated_pot(pos) else { return false };
    let held = pot.item();
    let joins = held.is_empty()
        || (held.item == stack.item
            && held.patch == stack.patch
            && held.count < i32::from(held.item.max_stack_size()));
    if !joins {
        return false;
    }
    // `decoratedPot.wobble(POSITIVE)` (`DecoratedPotBlock` `useItemOn`).
    wobble(server, level, pos, WobbleStyle::Positive);
    // `itemStack.consumeAndReturn(1, player)`.
    crate::items::consume_one(server, eid, hand);
    if let Some(pot) = server.level_mut(level).world.decorated_pot_mut(pos) {
        if pot.is_empty() {
            pot.set_item(ItemStack { item: stack.item, count: 1, patch: stack.patch.clone() });
        } else {
            pot.add_one();
        }
    }
    // `decoratedPot.setChanged()` (`DecoratedPotBlock`) marks the BE dirty; the chunk compound is the
    // save record here, so write the live pot through now rather than at an unrelated later save.
    server.level_mut(level).world.persist_decorated_pot(pos);
    beichen_world::behavior::block_entity_changed(&mut server.level_ctx(level), pos);
    let count = server.level(level).world.decorated_pot(pos).map_or(0, |p| p.item().count);
    // `pitchBend = count / maxStackSize`; `playSound(null, pos, DECORATED_POT_INSERT, BLOCKS, 1, 0.7 + 0.5 * pitchBend)`.
    let max = f32::from(stack.item.max_stack_size().max(1));
    let pitch = 0.7 + 0.5 * (count as f32 / max);
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:block.decorated_pot.insert",
        center(pos),
        SOURCE_BLOCKS,
        1.0,
        pitch,
    );
    block_change(server, level, eid, pos);
    true
}

/// `DecoratedPotBlock.useWithoutItem`: the insert-fail sound, a NEGATIVE wobble and the
/// game event. `false` when the position has no pot block entity (`PASS`).
pub fn use_without_item(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) -> bool {
    let level = server.player_level(eid);
    if server.level(level).world.decorated_pot(pos).is_none() {
        return false;
    }
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:block.decorated_pot.insert_fail",
        center(pos),
        SOURCE_BLOCKS,
        1.0,
        1.0,
    );
    wobble(server, level, pos, WobbleStyle::Negative);
    block_change(server, level, eid, pos);
    true
}

/// `DecoratedPotBlock.playerWillDestroy`: a tool in `#breaks_decorated_pots` without silk
/// touch cracks the pot before the break. Returns the state the break continues with.
/// `prevents_decorated_pot_shattering` is `[minecraft:silk_touch]` (`enchant_tags.json`).
pub fn player_will_destroy(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: BlockState,
    tool: &ItemStack,
) -> BlockState {
    if !beichen_world::decorated_pot::is_decorated_pot(state.block().name()) {
        return state;
    }
    if !mc_data::tags::item_contains("breaks_decorated_pots", tool.item.0) {
        return state;
    }
    if mc_loot::enchantment_level(tool, "minecraft:silk_touch") > 0 {
        return state;
    }
    let Some(cracked) = state.with_property("cracked", "true") else { return state };
    server.set_block(level, pos, cracked, 260);
    cracked
}

/// `Level.blockEvent(pos, block, 1, style.ordinal())`: the BE's `triggerEvent` half runs
/// here, the packet goes to every viewer of the chunk.
fn wobble(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, style: WobbleStyle) {
    let block = server.level(level).world.block_state(pos).block();
    let now = server.level(level).world_ticks.game_time();
    if let Some(pot) = server.level_mut(level).world.decorated_pot_mut(pos) {
        pot.start_wobble(now, style);
    }
    crate::containers::broadcast_block_event(server, level, pos, EVENT_POT_WOBBLES, style.ordinal(), block);
}

/// `level.gameEvent(player, BLOCK_CHANGE, pos)`.
fn block_change(server: &mut beichen_state::ServerState, level: LevelId, eid: i32, pos: BlockPos) {
    let state = server.level(level).world.block_state(pos);
    use beichen_world::LevelAccess as _;
    server.level_ctx(level).game_event_at(GameEvent::BLOCK_CHANGE, pos, GameEventCtx::of(Some(eid), Some(state)));
}

/// `unpackLootTable` (`RandomizableContainer`): a pending table is rolled once into the
/// held stack before any read or write of the pot's item
/// (`DecoratedPotBlockEntity.getTheItem`/`splitTheItem`/`setTheItem`,
/// `DecoratedPotBlockEntity`). `/item … block` writes call it before the
/// slot write, as `RandomizableContainer.setItem` does (`write_block_slot`).
pub fn unpack_loot_table(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let Some((table, seed)) = pending_table(&server.level(level).world, pos) else { return };
    let mut drops = roll_table_drops(&mut server.level_ctx(level), &table, seed, pos);
    crate::chest_loot::dispatch_loot_hook(server, &table, None, None, &mut drops);
    let rolled = drops
        .into_iter()
        .next()
        .unwrap_or_else(beichen_world::items_nbt::empty_stack);
    if let Some(pot) = server.level_mut(level).world.decorated_pot_mut(pos) {
        pot.finish_loot_table(rolled);
    }
    // `tryLoadLootTable` cleared the stored table and `getTheItem` now holds the roll; write that shape into the
    // chunk compound so `/data get`, block-write drops and a later unload see the same state.
    server.level_mut(level).world.persist_decorated_pot(pos);
}

/// The pot's pending `LootTable` + seed, if any (`DecoratedPotBlockEntity.lootTable`
/// / `lootTableSeed`).
fn pending_table(world: &beichen_world::World, pos: BlockPos) -> Option<(String, i64)> {
    world
        .decorated_pot(pos)
        .and_then(|p| p.loot_table_pending().map(|(t, s)| (t.to_string(), s)))
}

/// `BlockEntity.preRemoveSideEffects` → `Containers.dropContents` for a decorated pot
/// (`BlockEntity`, `ContainerSingleItem.BlockContainerSingleItem`,
/// `ContainerSingleItem`): the pot's one slot spills as an item entity at the
/// block's own cell. `getTheItem` rolls a pending `LootTable` first
/// (`DecoratedPotBlockEntity`), which is how an untouched trial-chamber
/// pot rolls `minecraft:pots/trial_chamber` when it breaks.
///
/// The pot item and its sherds are a separate path (`DecoratedPotBlock.getDrops`'s
/// `minecraft:sherds` dynamic drop, `DecoratedPotBlock`).
pub fn on_removed(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) {
    if !beichen_world::decorated_pot::is_decorated_pot(state.block().name()) {
        return;
    }
    if let Some((table, seed)) = pending_table(ctx.world(), pos) {
        let mut drops = roll_table_drops(ctx, &table, seed, pos);
        ctx.container_loot_hook(&table, &mut drops);
        let rolled = drops
            .into_iter()
            .next()
            .unwrap_or_else(beichen_world::items_nbt::empty_stack);
        if let Some(pot) = ctx.world_mut().decorated_pot_mut(pos) {
            pot.finish_loot_table(rolled);
        }
    }
    let Some(stack) = ctx
        .world()
        .decorated_pot(pos)
        .map(|p| p.item().clone())
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    // `Containers.dropContents` → `Containers.dropItemStack` (`Containers`) at the block's raw coordinates:
    // no scatter, the pot's own cell.
    ctx.drop_item_stack_at(pos, stack);
}

/// `DecoratedPotBlock.onProjectileHit` (`DecoratedPotBlock`): a projectile that may
/// interact with and break the pot cracks it (`setBlock` flags 260) and destroys it with its
/// drops (`destroyBlock(pos, true, projectile)`). `Projectile.mayBreak` gates both.
pub fn projectile_hit(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, projectile: i32) {
    if !crate::entities::projectile_may_break(server, projectile) {
        return;
    }
    let state = server.level(level).world.block_state(pos);
    let Some(cracked) = state.with_property("cracked", "true") else { return };
    server.set_block(level, pos, cracked, 260);
    server.destroy_block(level, pos, true, Some(projectile));
}

/// The table's rolled stacks. A non-zero seed rolls `RandomSource.create(seed)` (`LootContext`); a zero seed
/// draws the table's named sequence, else the level random (`LootTable.fill`, `LootTable`).
fn roll_table_drops(ctx: &mut crate::level_ctx::LevelCtx<'_>, table: &str, seed: i64, pos: BlockPos) -> Vec<ItemStack> {
    let sequence = {
        let tables = ctx.sim().loot_tables;
        if tables.get(table).is_none() {
            return Vec::new();
        }
        tables.named_random_sequence(table)
    };
    let day_time = ctx.level.world.level_dat.time_of_day;

    if seed != 0 {
        let sim = ctx.sim();
        let tables = sim.loot_tables;
        let Some(loot) = tables.get(table) else { return Vec::new() };
        let lc = mc_loot::LootContext {
            origin: Some([pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5]),
            item_modifiers: Some(sim.item_modifiers),
            predicates: Some(sim.predicates),
            raining: Some(sim.weather_rain),
            thundering: Some(sim.weather_thunder),
            day_time: Some(day_time),
            ..Default::default()
        };
        let mut rng = mc_random::RandomSource::create(seed);
        mc_loot::eval_table_with_tables_and_enchantments(loot, &lc, Some(tables), sim.enchantments, &mut VanillaRng(&mut rng))
    } else {
        let mut stream = ctx.take_loot_stream(sequence.as_deref());
        let drops = {
            let sim = ctx.sim();
            let tables = sim.loot_tables;
            if let Some(loot) = tables.get(table) {
                let lc = mc_loot::LootContext {
                    origin: Some([pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5]),
                    item_modifiers: Some(sim.item_modifiers),
                    predicates: Some(sim.predicates),
                    raining: Some(sim.weather_rain),
                    thundering: Some(sim.weather_thunder),
                    day_time: Some(day_time),
                    ..Default::default()
                };
                mc_loot::eval_table_with_tables_and_enchantments(
                    loot,
                    &lc,
                    Some(tables),
                    sim.enchantments,
                    &mut stream.rng(),
                )
            } else {
                Vec::new()
            }
        };
        ctx.put_loot_stream(stream);
        drops
    }
}
