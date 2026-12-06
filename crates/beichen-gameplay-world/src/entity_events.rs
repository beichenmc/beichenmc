//! Pre-mutation entity actions needed by Paper-style cosmetic listeners.
//! Payloads borrow live stacks; the listener mask is checked before encoding.

pub use beichen_state::hooks::EntityAction;

/// False prevents the action, before links, inventory, RNG or packets change.
/// Host calls run with `Server.game` detached: they intentionally do not re-enter
/// guests (documented in `docs/plugin-api.md`, R128).
pub fn allowed(server: &mut beichen_state::ServerState, action: EntityAction<'_>) -> bool {
    if !server.listens(action.kind()) || !server.has_game() {
        return true;
    }
    let mut game = server.take_game_slot();
    let allowed = game.as_mut().is_none_or(|g| g.on_entity_action(server.as_host_ops_mut(), action));
    let _ = server.swap_game_slot(game);
    allowed
}

/// `Mob.pickUpItem` and its overrides, before the first item/equipment mutation
/// (`Mob`).
pub fn pickup_allowed(server: &mut beichen_state::ServerState, entity: i32, item: i32) -> bool {
    if !server.listens(beichen_state::hooks::EventKind::EntityPickupItem) || !server.has_game() {
        return true;
    }
    let Some(stack) = server.entity_of(item).and_then(|e| match &e.data {
        beichen_player::entity::store::EntData::Item { stack, .. } => Some(stack.clone()),
        _ => None,
    }) else { return false };
    allowed(server, EntityAction::Pickup { entity, item, stack: &stack })
}
