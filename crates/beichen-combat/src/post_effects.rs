//! The per-player post-effect list (26.3): `Player.postEffects` (`Player`),
//! its dirty flag and tick flush (`ServerPlayer`), the
//! mutators (`ServerPlayer`), and the send (`ServerPlayer`).

use mc_protocol::packets::configuration::PostEffects;
use mc_protocol::Identifier;
use beichen_player::ConnExt;

use beichen_state::ServerState;

/// `ServerPlayer.addPostEffect` (`ServerPlayer`): false when the effect is
/// already present, else appended and the list marked dirty.
pub fn add(server: &mut ServerState, eid: i32, id: Identifier) -> bool {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return false };
    if p.post_effects.contains(&id) {
        return false;
    }
    p.post_effects.push(id);
    p.post_effects_dirty = true;
    true
}

/// `ServerPlayer.clearPostEffects` (`ServerPlayer`): false when the list was
/// already empty, else cleared and marked dirty.
pub fn clear(server: &mut ServerState, eid: i32) -> bool {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return false };
    if p.post_effects.is_empty() {
        return false;
    }
    p.post_effects.clear();
    p.post_effects_dirty = true;
    true
}

/// `ServerPlayer.removePostEffect` (`ServerPlayer`): dirty only when the
/// effect was in the list.
pub fn remove(server: &mut ServerState, eid: i32, id: &Identifier) -> bool {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return false };
    let before = p.post_effects.len();
    p.post_effects.retain(|e| e != id);
    let removed = p.post_effects.len() != before;
    if removed {
        p.post_effects_dirty = true;
    }
    removed
}

/// The `ServerPlayer.doTick` flush (`ServerPlayer`): send the list when dirty.
pub fn tick_player(server: &mut ServerState, eid: i32) {
    if server.players().players.get(&eid).is_some_and(|p| p.post_effects_dirty) {
        send(server, eid);
    }
}

/// `ServerPlayer.sendPostEffects` (`ServerPlayer`): clear the dirty flag and
/// send the whole list. The packet is `ClientboundPostEffectsPacket` in the play state
/// (`GameProtocols`).
pub fn send(server: &mut ServerState, eid: i32) {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    p.post_effects_dirty = false;
    let pkt = PostEffects { post_effects: p.post_effects.clone() };
    p.conn.send(PostEffects::PLAY_ID, &pkt);
}
