//! Adventure-mode placement and breaking (26.3). A player without `mayBuild` (adventure, and
//! spectator) may act on a block only through the `can_place_on` / `can_break` components:
//! - `ItemStack.useOn` (`ItemStack`): with no `mayBuild` and no `can_place_on`
//!   match on the clicked block, the use PASSes, so no item places a block or uses on it.
//! - `Player.mayUseItemAt` (`Player`): the same test for buckets, on the block the
//!   click hit (`BucketItem.use`, `BucketItem`).
//! - `Player.blockActionRestricted`: breaking needs `mayBuild`, or the held item's `can_break`
//!   matching the block. Spectators are always restricted.
//!
//! `ItemStack.canPlaceOnBlockInAdventureMode` / `canBreakBlockInAdventureMode`
//! (`ItemStack`) read the `AdventureModePredicate` component, whose `test` is "any
//! `BlockPredicate` matches" (`AdventureModePredicate`). The predicates are parsed by the
//! loot block-predicate parser, so `BlockPredicate` fields (`blocks`, `state`) behave as there.
//! Block-entity NBT matching (`BlockInWorld.getEntity`) is not modelled.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_loot::{block_predicate_matches, parse_block_predicate, BlockPredicate};
use mc_protocol::item::{DataComponent, ItemStack};

use crate::blocks::may_build;
use crate::items::held_stack;
use beichen_state::level::LevelId;
use beichen_player::GAMEMODE_SPECTATOR;

/// `AdventureModePredicate.predicates` of the named component (`can_place_on` or `can_break`).
/// A missing component is `None`; the NBT form is a single predicate or a list of them
/// (`ExtraCodecs.compactListCodec`, `AdventureModePredicate`).
fn predicates(stack: &ItemStack, name: &str) -> Option<Vec<BlockPredicate>> {
    let Some(DataComponent::AdventureModePredicate(tag)) = stack.patch.get_named(name) else {
        return None;
    };
    let json = mc_nbt::nbt_to_json(tag);
    let items: Vec<&serde_json::Value> = match &json {
        serde_json::Value::Array(list) => list.iter().collect(),
        single => vec![single],
    };
    items.into_iter().map(|v| parse_block_predicate(v).ok()).collect()
}

/// `AdventureModePredicate.test` on a block state: any predicate matches. A component that does not
/// parse matches nothing.
fn matches(stack: &ItemStack, name: &str, state: BlockState) -> bool {
    predicates(stack, name).is_some_and(|ps| ps.iter().any(|p| block_predicate_matches(p, state)))
}

/// `ItemStack.canPlaceOnBlockInAdventureMode` (`ItemStack`).
pub fn can_place_on(stack: &ItemStack, state: BlockState) -> bool {
    matches(stack, "can_place_on", state)
}

/// `ItemStack.canBreakBlockInAdventureMode` (`ItemStack`).
pub fn can_break(stack: &ItemStack, state: BlockState) -> bool {
    matches(stack, "can_break", state)
}

/// `Player.mayUseItemAt` (`Player`) for the block a click hit: `mayBuild`, or the
/// stack's `can_place_on` matches it.
pub fn may_use_item_at(server: &beichen_state::ServerState, player_id: i32, stack: &ItemStack, clicked: BlockPos) -> bool {
    if may_build(server, player_id) {
        return true;
    }
    let level = server.player_level(player_id);
    can_place_on(stack, server.level(level).world.block_state(clicked))
}

/// `Player.blockActionRestricted` (`Player`): a block the player may not break. Spectators are
/// always restricted; players with `mayBuild` never are; adventure needs the held `can_break` to match.
pub fn block_action_restricted(server: &beichen_state::ServerState, player_id: i32, level: LevelId, pos: BlockPos) -> bool {
    let Some(gamemode) = server.players().players.get(&player_id).map(|p| p.gamemode) else {
        // No player behind the id: nothing to restrict (only player breaks are gated).
        return false;
    };
    if gamemode == GAMEMODE_SPECTATOR {
        return true;
    }
    if may_build(server, player_id) {
        return false;
    }
    let state = server.level(level).world.block_state(pos);
    let held = held_stack(server, player_id, 0).unwrap_or_else(beichen_menu::empty_stack);
    !can_break(&held, state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_nbt::json::json_to_nbt;
    use mc_protocol::item::DataComponentPatch;

    fn stone_stack() -> ItemStack {
        ItemStack { item: mc_data::item::Item::from_name("minecraft:stick").expect("stick"), count: 1, patch: DataComponentPatch::default() }
    }

    fn with_component(name: &str, json: serde_json::Value) -> ItemStack {
        let mut stack = stone_stack();
        let tag = json_to_nbt(&json);
        stack.patch.set_named(name, DataComponent::AdventureModePredicate(tag));
        stack
    }

    fn stone() -> BlockState {
        mc_data::block::Block::from_name("minecraft:stone").expect("stone").default_state()
    }

    #[test]
    fn a_component_names_the_blocks_it_allows() {
        let allow_stone = with_component("can_break", serde_json::json!({"blocks": "minecraft:stone"}));
        assert!(can_break(&allow_stone, stone()));
        let allow_dirt = with_component("can_break", serde_json::json!([{"blocks": "minecraft:dirt"}]));
        assert!(!can_break(&allow_dirt, stone()), "a list of predicates matches only its blocks");
        assert!(!can_place_on(&allow_stone, stone()), "can_place_on is separate from can_break");
        assert!(!can_break(&stone_stack(), stone()), "no component matches nothing");
    }

    #[test]
    fn an_unparseable_component_matches_nothing() {
        let bad = with_component("can_place_on", serde_json::json!({"blocks": 7}));
        assert!(!can_place_on(&bad, stone()));
    }
}
