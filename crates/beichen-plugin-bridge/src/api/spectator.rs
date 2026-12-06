//! `spectator` interface — the reduced-F3 debug reconcile a spectator's
//! dimension change triggers (R88). The InvSee++ view a spectator's camera
//! change opens is a guest now (`plugins/lib/invsee`).

use mc_protocol::packets::play_clientbound_world as wp;
use uuid::Uuid;

use super::super::ctx::{ServerCtx, uuid_by_any};
use super::Api;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use wit::types as wt;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

impl Api<'_> {
    /// `SpectatorDebugInfoService.forceReconcileNextTick`'s answer, sent now
    /// (`SpectatorDebugInfoService`): the guest supplies the roster bit
    /// `shouldRestrictSpectator` computed, the host ORs in the
    /// `reduced_debug_info` game rule (`DebugInfoPort.isWorldReduced`)
    /// and writes the `ClientboundEntityEventPacket` 22/23
    /// (`ProtocolLibDebugInfoAdapter`). False for an unknown player.
    pub fn force_reduced_debug(&mut self, player: Uuid, reduced: bool) -> bool {
        use beichen_player::conn::ConnExt;
        let Some(eid) = self.eid(player) else {
            return false;
        };
        let world_reduced =
            beichen_world::gamerules::get_bool(&self.server.core().gamerules, "reduced_debug_info");
        let event_id = if reduced || world_reduced {
            mc_data::entity_event::REDUCED_DEBUG_INFO
        } else {
            mc_data::entity_event::FULL_DEBUG_INFO
        };
        if let Some(p) = self.server.players().players.get(&eid) {
            p.conn.send(
                wp::EntityEvent::ID,
                &wp::EntityEvent {
                    entity_id: eid,
                    event_id,
                },
            );
        }
        true
    }
}

impl wit::spectator::Host for ServerCtx {
    /// The reduced-F3 reconcile (R88).
    fn force_next_debug_tick(&mut self, player: wt::PlayerId, reduced: bool) -> R<bool> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(false);
        };
        Ok(api.force_reduced_debug(uuid, reduced))
    }
}
