//! `MapItemSavedData.tickCarriedBy` (`MapItemSavedData`),
//! run by `MapItem.inventoryTick` for every map a player holds (`MapItem`):
//! the viewer list, the player markers, and the icons the map item itself carries
//! (`MapItemSavedData.addTargetDecoration`, which `tickCarriedBy` merges into
//! the saved data).
//!
//! Deviations, both in the removed-player path:
//! - A viewer that has left the server is detected by its missing player entry. Vanilla
//!   checks `Player.isRemoved()` on the object it still holds; the port has no such object.
//! - A departed viewer's invisibility-armour check is skipped: its marker was
//!   already removed by the branch above.
//!
//! Not ported: the item-frame path (`placedInFrame != null`, `ServerEntity`),
//! since this port's item frames hold no maps.

use mc_protocol::item::{DataComponent, ItemStack};

use mc_protocol::item::MapDecorationEntry;
use super::decoration;
use super::render::{inventory_stacks, same_dimension, FEET_FLAT, HEAD_FLAT};
use beichen_player::Inventory;

/// `MapItem.getSavedData` matcher (`MapItemSavedData.mapMatcher`): a filled or
/// explorer map item with this id.
fn holds_map(stack: &ItemStack, map_id: i32) -> bool {
    super::render::is_map_item(stack.item.name())
        && matches!(stack.patch.get(mc_data::components::MAP_ID), Some(DataComponent::MapId(id)) if *id == map_id)
}

/// `hasMapInvisibilityItemEquipped` (`MapItemSavedData`): an armour slot holds
/// an item of `#minecraft:map_invisibility_equipment`.
fn wears_map_invisibility(inv: &Inventory) -> bool {
    (HEAD_FLAT..=FEET_FLAT).any(|flat| {
        inv.slots
            .get(flat)
            .and_then(|s| s.0.as_ref())
            .is_some_and(|s| item_in_tag(s.item.name(), "map_invisibility_equipment"))
    })
}

/// Whether the item `name` is in the `minecraft:item` tag `tag`.
fn item_in_tag(name: &str, tag: &str) -> bool {
    let Some(id) = mc_data::registry::protocol_id("minecraft:item", name) else { return false };
    mc_data::tags::get("minecraft:item", tag).is_some_and(|ids| ids.contains(&id))
}

/// `MapItemSavedData.tickCarriedBy(tickingPlayer, itemStack, null)` for map `map_id`, held by
/// entity `ticking`. A map with no saved data is skipped, as `MapItem.getSavedData` returns null.
pub fn tick_carried_by(server: &mut beichen_state::ServerState, ticking: i32, map_id: i32) {
    let (core, worlds, players, _) = server.state_split_mut();
    let Some(p) = players.players.get(&ticking) else { return };
    let ticking_name = p.identity.name.as_str();
    let ticking_level = p.level.0 as usize;
    let dir = &worlds.levels[0].world.dir;
    let Some(data) = core.maps.data_mut(dir, map_id) else { return };

    // `if (!carriedByPlayers.containsKey(tickingPlayer))`: a new viewer.
    data.holding_player(ticking, ticking_name);

    // `if (!tickingPlayer.getInventory().contains(mapMatcher)) removeDecoration(name)`.
    let ticking_has_map = players
        .players
        .get(&ticking)
        .is_some_and(|p| inventory_stacks(&p.inventory).any(|s| holds_map(s, map_id)));
    if !ticking_has_map {
        data.remove_decoration(ticking_name);
    }

    // `for (i = 0; i < carriedBy.size(); i++)`. The index moves on after a
    // removal, so the viewer that followed it is skipped, as in vanilla.
    let mut i = 0;
    while let Some((other, other_name)) = data.carried_by_at(i) {
        let other_player = players.players.get(&other);
        let other_has_map = other_player
            .is_some_and(|op| inventory_stacks(&op.inventory).any(|s| holds_map(s, map_id)));
        match other_player {
            Some(op) if other_has_map => {
                // `placedInFrame == null && otherPlayer.level().dimension() == this.dimension
                // && this.trackingPosition` → the player marker.
                let op_level = op.level.0 as usize;
                let (x, z, y_rot) = (op.pos.x, op.pos.z, op.y_rot);
                if data.tracking_position && same_dimension(&data.dimension, &worlds.levels[op_level].dimension) {
                    let time = worlds.levels[op_level].world_ticks.game_time();
                    data.add_decoration(
                        &decoration::PLAYER,
                        &other_name,
                        x,
                        z,
                        y_rot as f64,
                        None,
                        Some(time),
                    );
                }
            }
            _ => {
                // `carriedByPlayers.remove`, `carriedBy.remove`, `removeDecoration(name)`.
                data.remove_holder(other);
                data.remove_decoration(&other_name);
            }
        }
        // `if (!otherPlayer.equals(tickingPlayer) && hasMapInvisibilityItemEquipped(otherPlayer))`
        // : another viewer in invisibility armour loses its marker.
        if other != ticking && other_player.is_some_and(|op| wears_map_invisibility(&op.inventory)) {
            data.remove_decoration(&other_name);
        }
        i += 1;
    }

    // : the item's own icons that the saved data does not show yet. Empty (and
    // allocation-free) once merged, since the map keeps its decorations.
    let pending: Vec<(String, MapDecorationEntry)> = players
        .players
        .get(&ticking)
        .and_then(|p| {
            inventory_stacks(&p.inventory).find(|s| holds_map(s, map_id))
        })
        .and_then(|stack| match stack.patch.get(mc_data::components::MAP_DECORATIONS) {
            Some(DataComponent::MapDecorations(list)) => Some(
                list.iter()
                    .filter(|(key, _)| !data.has_decoration(key))
                    .cloned()
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default();
    if !pending.is_empty() {
        let time = worlds.levels[ticking_level].world_ticks.game_time();
        for (key, entry) in pending {
            if let Some(ty) = decoration::ALL.get(entry.type_id as usize).copied() {
                data.add_decoration(ty, &key, entry.x, entry.z, entry.rotation as f64, None, Some(time));
            }
        }
    }
}
