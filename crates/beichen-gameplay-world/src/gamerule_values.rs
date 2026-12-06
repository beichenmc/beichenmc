//! `ServerboundClientCommandPacket.Action.REQUEST_GAMERULE_VALUES` — the
//! gamerule screen's request and its `ClientboundGameRuleValuesPacket` reply
//! (`ServerGamePacketListenerImpl`).

use beichen_world::gamerules::{display, VANILLA_RULES};
use mc_protocol::packets::play_clientbound_ui as wp;
use mc_protocol::Identifier;

use beichen_player::conn::ConnExt;

/// `Permissions.COMMANDS_GAMEMASTER` (level 2): the gate on
/// `sendGameRuleValues` (`ServerGamePacketListenerImpl`).
const COMMANDS_GAMEMASTER: u8 = 2;

/// `ServerGamePacketListenerImpl.sendGameRuleValues`: a
/// gamemaster gets the current value of every game rule in the registry, any
/// other player gets nothing (vanilla logs a warning and returns).
pub fn send_gamerule_values(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    if p.op_level < COMMANDS_GAMEMASTER {
        tracing::warn!(
            "Player {} tried to request game rule values without required permissions",
            p.identity.name
        );
        return;
    }
    // `GameRules.availableRules()` is the whole 26.3 registry, the same set
    // `/gamerule` reads; each value is `GameRule.serialize` ("true"/"false" or
    // the int), which `display` already produces.
    let values: Vec<(Identifier, String)> = VANILLA_RULES
        .iter()
        .map(|(rule, _)| (Identifier::vanilla(*rule), display(&server.core().gamerules, rule)))
        .collect();
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.conn.send(wp::GameRuleValues::ID, &wp::GameRuleValues { values });
}
