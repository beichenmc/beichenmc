//! Campfire tick host — `Feature::Furnaces` system (campfire cooking).
//!
//! The block entity lives in `beichen_world::campfire`; this module
//! registers the tick (`CampfireBlock.getTicker` lit/unlit choice), wires
//! the campfire cooking table as [`CampfireRecipes`], and ports
//! `CampfireBlock.useItemOn` food placement.
//!
//! Vanilla anchors: `CampfireBlockEntity.cookTick`/`cooldownTick`/
//! `placeFood`, `CampfireBlock.getTicker` (`CampfireBlock`),
//! `CampfireBlock.useItemOn` (`CampfireBlock`).

use crate::host::WorldOps as _;
use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;

use beichen_state::entity_util::InteractionResult;
use beichen_world::access::LevelAccess;
use beichen_world::campfire::{cooldown_tick, cook_tick, persist, CampfireRecipes};

/// `CampfireRecipes` over the vanilla campfire cooking table.
pub struct VanillaCampfireRecipes;

impl CampfireRecipes for VanillaCampfireRecipes {
    fn cooked_result(&self, input: &ItemStack) -> Option<ItemStack> {
        beichen_menu::cooking::find_cooking(beichen_menu::cooking::CookingKind::Campfire, input)
            .map(|r| r.assemble())
    }
    fn cooking_time(&self, input: &ItemStack) -> Option<i32> {
        beichen_menu::cooking::find_cooking(beichen_menu::cooking::CookingKind::Campfire, input)
            .map(|r| r.cooking_time)
    }
}

/// Block name → soul-campfire variant (both share `CampfireBlockEntity`).
fn is_campfire(name: &str) -> bool {
    name.ends_with("campfire")
}

/// `Level.tickBlockEntities` for campfires — `Feature::Furnaces` system.
/// Each ticker runs only inside `Level.shouldTickBlocksAt`
/// (`Level`,
/// `ServerLevel`).
pub fn tick(server: &mut beichen_state::ServerState) {
    let recipes = VanillaCampfireRecipes;
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        // `Level.tickBlockEntities` runs inside `ServerLevel.tick`'s
        // `emptyTime < 300` gate (`ServerLevel`).
        if !server.worlds().levels[i].entities_tick() {
            continue;
        }
        let mut ctx = server.level_ctx(id);
        let mut campfires = std::mem::take(&mut ctx.world_mut().campfires);
        let mut dead = Vec::new();
        let mut sync_positions: Vec<(BlockPos, mc_nbt::Compound)> = Vec::new();
        for (j, (pos, c)) in campfires.iter_mut().enumerate() {
            if !ctx.world().should_tick_block_entity_at(*pos) {
                continue;
            }
            let state = ctx.get_block(*pos);
            let name = state.block().name().to_string();
            if !is_campfire(&name) {
                dead.push(j);
                continue;
            }
            let items_before = c.items.clone();
            // `CampfireBlock.getTicker`: lit → `cookTick`, unlit →
            // `cooldownTick`.
            let changed = if state.property("lit") == Some("true") {
                cook_tick(&mut ctx, *pos, c, &recipes)
            } else {
                cooldown_tick(c)
            };
            if changed {
                persist(ctx.world_mut(), *pos, c);
                if c.items != items_before {
                    if let Some(tag) = ctx.world().block_entity(*pos).cloned() {
                        sync_positions.push((*pos, tag));
                    }
                }
            }
        }
        for j in dead.into_iter().rev() {
            campfires.swap_remove(j);
        }
        ctx.world_mut().campfires = campfires;
        drop(ctx);
        for (pos, tag) in sync_positions {
            crate::blocks::broadcast_block_entity(server, id, pos, tag);
        }
    }
}

/// `CampfireBlock.useItemOn` (`CampfireBlock`): a campfire-input
/// item is placed into the first free slot (`placeFood`, which consumes one
/// via `placeItem.consumeAndReturn(1, sourceEntity)`). Returns the arm's
/// result: `SUCCESS_SERVER` placed, `CONSUME` when `placeFood` fails,
/// `TRY_WITH_EMPTY_HAND` for a non-input.
pub fn use_campfire(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, stack: &ItemStack) -> InteractionResult {
    let recipes = VanillaCampfireRecipes;
    if !beichen_menu::cooking::accepts_input(beichen_menu::cooking::CookingKind::Campfire, stack) {
        return InteractionResult::TryWithEmptyHand;
    }
    let level = server.player_level(eid);
    let world = &mut server.level_mut(level).world;
    world.ensure_campfire(pos);
    let Some(c) = world.campfire_mut(pos) else { return InteractionResult::TryWithEmptyHand };
    if !c.place_food(stack, &recipes) {
        // `placeFood` false with a valid input → `InteractionResult.CONSUME`
        // (the click is consumed, nothing happens).
        return InteractionResult::Consume;
    }
    let c = c.clone();
    persist(world, pos, &c);
    if let Some(tag) = server.level(level).world.block_entity(pos).cloned() {
        crate::blocks::broadcast_block_entity(server, level, pos, tag);
    }
    // `player.awardStat(INTERACT_WITH_CAMPFIRE)` (`CampfireBlock`) is a
    // `minecraft:custom` counter this port does not keep yet.
    crate::items::consume_one(server, eid, hand);
    InteractionResult::SuccessServer
}
