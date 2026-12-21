//! Presentation-only player skin masking (`beichenmc:skin-mask@0.1.0`).
//!
//! A guest (for example a disguise/anonymous mode) hides a player's skin
//! by suppressing the `textures` property in the player-info entries the
//! server sends to viewers. The authoritative login profile is never
//! touched: the flag lives on the player record (`Player::skin_hidden`)
//! and the entry builder omits `textures` while it is set, so revealing
//! simply clears the flag and the real textures return on the
//! re-broadcast. Later joiners get the masked entry from the same
//! builder, and no spoofed property is ever fabricated — the entry
//! carries the player's real profile minus the one suppressed property.
//!
//! Takes `&mut dyn HostOps` like the other gameplay seams the plugin
//! bridge calls (`gamerule_sync::set_gamerule`): the roster is reached
//! through `players_mut`, and the immediate viewer refresh through the
//! `HostOps::refresh_player_info` override the server installs.

use beichen_state::hooks::HostOps;
use uuid::Uuid;

/// Set or clear the skin mask for `uuid` and re-broadcast the masked (or
/// restored) player-info entry to online viewers. Returns `true` when
/// the state changed; repeating the current state — or naming a player
/// who is not online — is a deduped no-op with no packets sent.
pub fn set_skin_hidden(server: &mut dyn HostOps, uuid: Uuid, hidden: bool) -> bool {
    let changed = {
        let Some(player) = server
            .players_mut()
            .players
            .values_mut()
            .find(|p| p.identity.uuid == uuid)
        else {
            return false;
        };
        if player.skin_hidden == hidden {
            return false;
        }
        player.skin_hidden = hidden;
        true
    };
    if changed {
        server.refresh_player_info(uuid);
    }
    changed
}

/// Set or clear the per-viewer skin-mask bypass flag for `viewer_uuid` and
/// refresh every currently `skin_hidden` subject for that viewer alone.
/// Returns `true` when the state changed; repeating the current state — or
/// naming an offline viewer — is a deduped no-op with no packets sent.
pub fn set_skin_mask_bypass(server: &mut dyn HostOps, viewer_uuid: Uuid, bypass: bool) -> bool {
    let changed = {
        let Some(viewer) = server
            .players_mut()
            .players
            .values_mut()
            .find(|p| p.identity.uuid == viewer_uuid)
        else {
            return false;
        };
        if viewer.skin_mask_bypass == bypass {
            return false;
        }
        viewer.skin_mask_bypass = bypass;
        true
    };
    if changed {
        server.refresh_skin_masked_for_viewer(viewer_uuid);
    }
    changed
}
