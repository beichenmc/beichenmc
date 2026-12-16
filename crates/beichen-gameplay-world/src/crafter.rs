//! `CrafterBlock.dispenseFrom` and `CrafterBlockEntity` (26.3):
//! `world/level/block/CrafterBlock`, `world/level/block/entity/CrafterBlockEntity`.
//!
//! The scheduled 4-tick `CrafterBlock.tick` (`CrafterBlock`) is handed to
//! the host by `beichen-world/src/ticks.rs`; the block entity's `serverTick`
//! (`CrafterBlockEntity`) runs in the `BLOCK_ENTITIES` phase.
//!
//! `CrafterBlock.dispenseFrom`: the 3x3 grid through
//! `CrafterBlock.getPotentialResults` (the `RecipeManager` lookup), then
//! `dispenseItem` for the result and each remaining item, then one item
//! shrinks out of every non-empty grid slot. The container the crafter
//! faces is `HopperBlockEntity.getContainerAt` + `addItem`, the rest drops
//! through `DefaultDispenseItemBehavior.spawnItem` with the 1049/2010 events.
//!
//! Not modelled: the `CrafterRecipeCrafted` advancement trigger and the
//! `ContainerData` slot-state animation packet; the block entity's `disabled_slots`
//! and `triggered` are plain compound fields (`items_nbt`).

use crate::host::WorldOps as _;
use beichen_menu::click::MapSource;
use beichen_world::blocks::{connect::offset, dir, prop, set};
use beichen_world::items_nbt::{empty_stack, items_from_be, items_to_be};
use beichen_world::list_container::stack_max_stack_size;
use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_nbt::Tag;
use mc_protocol::item::ItemStack;

use beichen_state::level::LevelId;

/// `CrafterBlockEntity.craftingTicksRemaining` after a craft (`CrafterBlock`).
const CRAFTING_TICKS: i32 = 6;
/// `CrafterBlockEntity` grid size (`getContainerSize`, `CrafterBlockEntity`).
const SIZE: usize = 9;
/// `CrafterBlock`'s 3x3 grid (`CrafterBlockEntity.getWidth`/`getHeight`).
const GRID: usize = 3;

/// `CrafterBlockEntity.serverTick` (`CrafterBlockEntity`): one tick of the
/// crafting animation; at zero the block's `CRAFTING` goes false.
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        if !server.worlds().levels[i].entities_tick() || server.worlds().levels[i].world.crafters.is_empty() {
            continue;
        }
        let positions: Vec<BlockPos> = server
            .level(id)
            .world
            .crafters
            .iter()
            .copied()
            .filter(|p| {
                server.level(id).world.should_tick_block_entity_at(*p)
                    && server.level(id).world.block_state(*p).block().name() == "minecraft:crafter"
            })
            .collect();
        for pos in positions {
            let state = server.level(id).world.block_state(pos);
            let stored = {
                let Some(be) = server.level(id).world.block_entity(pos) else {
                    continue;
                };
                be.get_int("crafting_ticks_remaining").unwrap_or(0)
            };
            // `serverTick`: only a counter of 0 or more does anything, and it drops
            // to `-1` after the last frame, so an idle crafter costs one read and no write.
            let remaining = stored - 1;
            if remaining < 0 {
                continue;
            }
            let Some(mut be) = server.level(id).world.block_entity(pos).cloned() else {
                continue;
            };
            be.insert("crafting_ticks_remaining", Tag::Int(remaining));
            server.level_mut(id).world.set_block_entity(pos, be);
            if remaining == 0 && prop(state, "crafting") == Some("true") {
                server.set_block(id, pos, set(state, "crafting", "false"), 3);
            }
        }
    }
}

/// `CrafterBlock.dispenseFrom` (`CrafterBlock`), run from the scheduled
/// tick `CrafterBlock.neighborChanged` arms.
pub fn dispense_from(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let state = server.level(level).world.block_state(pos);
    if state.block().name() != "minecraft:crafter" {
        return;
    }
    let Some(be) = server.level(level).world.block_entity(pos).cloned() else {
        return;
    };
    let mut items = items_from_be(&be, SIZE);
    // `CrafterBlock.getPotentialResults` over the 3x3 grid.
    let Some(input) = beichen_menu::recipes::positioned_input(GRID, GRID, &items) else {
        no_recipe(server, level, pos);
        return;
    };
    // `CrafterBlock`: `Recipe.assemble`, then `ItemStack.onCraftedBySystem`
    // (the map post-process).
    let dir_path = server.level(level).world.dir.clone();
    let found = {
        let mut maps = crate::maps::ServerMaps {
            store: &mut server.core_mut().maps,
            dir: &dir_path,
        };
        beichen_menu::recipes::find_crafting(&input, Some(&mut maps)).map(|(id, mut results)| {
            maps.crafted_post_process(&mut results);
            (id, results)
        })
    };
    let Some((recipe_id, results)) = found else {
        // `CrafterBlock`: no recipe posts `levelEvent(1050)`.
        no_recipe(server, level, pos);
        return;
    };
    // `CrafterBlock`: an empty assembled result posts the same event.
    if results.is_empty() {
        no_recipe(server, level, pos);
        return;
    }
    // `CrafterBlock`: six crafting ticks and CRAFTING true.
    let mut be = be;
    be.insert("crafting_ticks_remaining", Tag::Int(CRAFTING_TICKS));
    server.level_mut(level).world.set_block_entity(pos, be);
    if let Some(next) = state.with_property("crafting", "true") {
        server.set_block(level, pos, next, 2);
    }
    // `CrafterBlock`: the result, then every non-empty remaining item.
    dispense_item(server, level, pos, state, &results, &recipe_id, &items);
    let remainders: Vec<ItemStack> = items
        .iter()
        .filter(|stack| !stack.is_empty())
        .filter_map(|stack| {
            // `Recipe.getRemainingItems`: the item's crafting remainder, else the source
            // stack a special recipe keeps (`recipes::grid_keeps`).
            beichen_menu::recipes::crafting_remainder(stack.item)
                .map(|template| template.create())
                .or_else(|| {
                    beichen_menu::recipes::grid_keeps(&recipe_id, stack).then(|| ItemStack {
                        count: 1,
                        ..stack.clone()
                    })
                })
        })
        .collect();
    for remainder in &remainders {
        dispense_item(server, level, pos, state, remainder, &recipe_id, &items);
    }
    // `CrafterBlock`: every non-empty grid slot shrinks by one.
    for stack in items.iter_mut() {
        if !stack.is_empty() {
            stack.count -= 1;
            if stack.count <= 0 {
                *stack = empty_stack();
            }
        }
    }
    let mut be = server
        .level(level)
        .world
        .block_entity(pos)
        .cloned()
        .unwrap_or_default();
    be.insert("Items", Tag::List(items_to_be(&items)));
    server.level_mut(level).world.set_block_entity(pos, be);
    beichen_world::behavior::block_entity_changed(&mut server.level_ctx(level), pos);
}

/// `CrafterBlock`: no recipe (or an empty result) posts `levelEvent(1050)`.
fn no_recipe(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    crate::entities::broadcast_level_event(server, level, 1050, pos, 0);
}

/// `CrafterBlock.dispenseItem` (`CrafterBlock`): the container the crafter
/// faces takes the stack, the rest drops in front of it.
fn dispense_item(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: BlockState,
    stack: &ItemStack,
    recipe: &str,
    items: &[ItemStack],
) {
    let front = orientation_front(state);
    let target = offset(pos, front);
    let target_state = server.level(level).world.block_state(target);
    let target_name = target_state.block().name();
    let mut remaining = stack.clone();
    // `CrafterBlock`: the destination is resolved ONCE per dispense
    // (`HopperBlockEntity.getContainerAt(level, pos.relative(direction))`), then the branch is
    // `into instanceof CrafterBlockEntity || results.getCount() > into.getMaxStackSize(results)`.
    // `into.getMaxStackSize(results)` is the CONTAINER's cap (`Container`), not the item's.
    if target_name == "minecraft:composter" {
        // `ComposterBlock.getContainer`: level 8 is the one-slot bone meal output and
        // level 7 an empty container with no slots, so neither takes an item. Below 7 the input takes
        // exactly ONE item through the handle (`InputContainer.getMaxStackSize`), and
        // `setChanged` spends it into `addLayer` and sets `changed`, rejecting every further insert
        // through that same handle: vanilla advances ONE layer per dispense and drops the
        // remainder (`CrafterBlock`). Re-opening the input per item composts the whole stack
        // and deletes the rest (`BMC-41`).
        if beichen_world::blocks::misc::composter_level(target_state) < 7
            && let Some(rest) = crate::hopper::insert_stack_into_container(
                server,
                level,
                target,
                dir::opposite(front),
                &remaining,
            )
        {
            remaining = rest;
        }
    } else if target_name == "minecraft:crafter"
        || remaining.count > stack_max_stack_size(&remaining)
    {
        // `CrafterBlock`: one item per `addItem` call, repeated while it makes progress.
        while !remaining.is_empty() {
            let one = ItemStack {
                count: 1,
                ..remaining.clone()
            };
            match crate::hopper::insert_into_container(
                server,
                level,
                target,
                dir::opposite(front),
                &one,
            ) {
                Some(true) => remaining.count -= 1,
                _ => break,
            }
        }
    } else if let Some(rest) = crate::hopper::insert_stack_into_container(
        // `CrafterBlock`: whole-stack `addItem` calls repeated while they make progress.
        // One pass here already fills every face slot up to its cap, so a repeat cannot move another
        // item: a container that takes fewer items per call is the one-at-a-time branch above, and the
        // composter's one-item input is handled before it.
        server,
        level,
        target,
        dir::opposite(front),
        &remaining,
    ) {
        remaining = rest;
    }
    if remaining.is_empty() {
        return;
    }
    // `DefaultDispenseItemBehavior.spawnItem(level, remaining, 6, direction, itemSpawnOffset)`
    // (`CrafterBlock`).
    let (dx, dy, dz) = dir::step(front);
    let position = Vec3::new(
        pos.x as f64 + 0.5 + 0.7 * dx as f64,
        pos.y as f64 + 0.5 + 0.7 * dy as f64,
        pos.z as f64 + 0.5 + 0.7 * dz as f64,
    );
    crate::dispenser::spawn_item(server, level, remaining, front, position);
    // `CrafterBlock`: `CRAFTER_RECIPE_CRAFTED` for every player in the
    // 17-block cube at the crafter's centre, raised before the 1049/2010 events.
    crafter_recipe_crafted(server, level, pos, recipe, items);
    crate::entities::broadcast_level_event(server, level, 1049, pos, 0);
    crate::entities::broadcast_level_event(server, level, 2010, pos, front as i32);
}

/// `FrontAndTop.front()` (`FrontAndTop`) from the block's `orientation`
/// (`CrafterBlock.ORIENTATION`): the property is `<front>_<top>`.
fn orientation_front(state: BlockState) -> u8 {
    let Some(orientation) = prop(state, "orientation") else {
        return dir::NORTH;
    };
    let front = orientation.split('_').next().unwrap_or("north");
    dir::from_name(front).unwrap_or(dir::NORTH)
}

/// `CrafterBlock.dispenseItem` (`CrafterBlock`): `CRAFTER_RECIPE_CRAFTED` for
/// every `ServerPlayer` whose box intersects the 17-block cube at the crafter's centre
/// (`AABB.ofSize(centerPos, 17, 17, 17)`; `getEntitiesOfClass` uses
/// `EntitySelector.NO_SPECTATORS`, so spectators are excluded).
fn crafter_recipe_crafted(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    recipe: &str,
    items: &[ItemStack],
) {
    let centre = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    let area = Aabb::new(
        centre.x - 8.5,
        centre.y - 8.5,
        centre.z - 8.5,
        centre.x + 8.5,
        centre.y + 8.5,
        centre.z + 8.5,
    );
    let players: Vec<i32> = server
        .players().players
        .values()
        .filter(|p| {
            p.level == level
                && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                && area.intersects(&beichen_combat::health::player_hitbox(p.pos))
        })
        .map(|p| p.eid)
        .collect();
    for eid in players {
        crate::advancements::trigger(
            server,
            eid,
            &mc_advancements::Event::CrafterRecipeCrafted {
                recipe,
                ingredients: items,
            },
        );
    }
}
