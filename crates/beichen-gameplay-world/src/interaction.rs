//! `Interaction` (`Interaction`) — the plugin-facing hitbox that
//! records the last player right-click (`interaction`) and attack
//! (`attack`) as `(uuid, level game time)`.
//!
//! Vanilla anchors:
//! - `Interaction.skipAttackInteraction` — the `Attackable`
//!   arm: record the attack, no damage (`hurtServer` returns false),
//!   `return !this.getResponse()`.
//! - `Interaction.interact` — record the interaction and
//!   `InteractionResult.CONSUME`.

use beichen_player::entity::store::EntData;
use uuid::Uuid;


/// `new Interaction.PlayerAction(player.getUUID(), level.getGameTime())`.
fn player_action(server: &beichen_state::ServerState, player_id: i32) -> Option<(Uuid, i64)> {
    let p = server.players().players.get(&player_id)?;
    let game_time = server
        .level(p.level)
        .world_ticks
        .game_time();
    Some((p.identity.uuid, game_time))
}

/// `Interaction.skipAttackInteraction`'s record.
pub fn record_attack(server: &mut beichen_state::ServerState, entity_id: i32, player_id: i32) {
    let Some(action) = player_action(server, player_id) else { return };
    if let Some(e) = server.entity_of_mut(entity_id) {
        if let EntData::Interaction { attack, .. } = &mut e.data {
            *attack = Some(action);
        }
    }
}

/// `Interaction.interact`'s record.
pub fn record_interaction(server: &mut beichen_state::ServerState, entity_id: i32, player_id: i32) {
    let Some(action) = player_action(server, player_id) else { return };
    if let Some(e) = server.entity_of_mut(entity_id) {
        if let EntData::Interaction { interaction, .. } = &mut e.data {
            *interaction = Some(action);
        }
    }
}

/// `Interaction.getLastAttacker()` — the recorded player, if
/// still online. (Vanilla resolves by uuid through the level's player
/// list; the port's single-level player map is keyed by eid.)
pub fn last_attacker(server: &beichen_state::ServerState, entity_id: i32) -> Option<i32> {
    let uuid = match server.entity_of(entity_id).map(|e| &e.data) {
        Some(EntData::Interaction { attack, .. }) => attack.map(|(uuid, _)| uuid)?,
        _ => return None,
    };
    server
        .players().players
        .values()
        .find(|p| p.identity.uuid == uuid)
        .map(|p| p.eid)
}

/// `Interaction.getTarget()` — the recorded interactor.
pub fn last_interactor(server: &beichen_state::ServerState, entity_id: i32) -> Option<i32> {
    let uuid = match server.entity_of(entity_id).map(|e| &e.data) {
        Some(EntData::Interaction { interaction, .. }) => interaction.map(|(uuid, _)| uuid)?,
        _ => return None,
    };
    server
        .players().players
        .values()
        .find(|p| p.identity.uuid == uuid)
        .map(|p| p.eid)
}
