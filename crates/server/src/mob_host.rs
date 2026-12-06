//! Concrete [`beichen_mobs::MobUpcalls`] table registered at `Server::new`.
//!
//! Connects `beichen-mobs` to the server's tick-loop effect flushes and
//! spawn-request drain without generic monomorphization.

use beichen_mobs::MobUpcalls;

use crate::server::Server;

pub(crate) static MOB_UPCALLS: MobUpcalls = MobUpcalls {
    flush_sounds: |s| Server::flush_sounds(Server::from_state_mut(s)),
    flush_damage_and_heals: |s| Server::flush_damage_and_heals(Server::from_state_mut(s)),
    flush_entity_effects: |s| Server::flush_entity_effects(Server::from_state_mut(s)),
    drain_spawn_requests: |s| crate::world::spawn::drain_spawn_requests(Server::from_state_mut(s)),
};
