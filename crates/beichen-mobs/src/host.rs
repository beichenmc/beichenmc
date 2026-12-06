//! Concrete upward-callback table ([`MobUpcalls`]) and `ServerState`
//! extension methods ([`MobOps`]) for `beichen-mobs`.
//!
//! Only 4 server-loop flush callbacks (`flush_sounds`, `flush_damage_and_heals`,
//! `flush_entity_effects`, `drain_spawn_requests`) go upward into `beichen-server`;
//! everything else operates directly on concrete `&ServerState` / `&mut ServerState`
//! with zero `<H: MobHost>` generics.

use std::sync::OnceLock;

use beichen_state::ServerState;
use beichen_state::level::LevelId;
use uuid::Uuid;

use crate::mobs::MobAiScratch;

/// Upward tick-loop flush callbacks from `beichen-mobs` into `beichen-server`,
/// registered once at `Server::new`.
pub struct MobUpcalls {
    pub flush_sounds: fn(&mut ServerState),
    pub flush_damage_and_heals: fn(&mut ServerState),
    pub flush_entity_effects: fn(&mut ServerState),
    pub drain_spawn_requests: fn(&mut ServerState),
}

static UPCALLS: OnceLock<&'static MobUpcalls> = OnceLock::new();

/// Register `MobUpcalls` once at server startup (`Server::new`).
pub fn register_upcalls(upcalls: &'static MobUpcalls) {
    let _ = UPCALLS.set(upcalls);
}

#[inline]
fn upcalls() -> &'static MobUpcalls {
    UPCALLS
        .get()
        .expect("beichen_mobs::register_upcalls must run in Server::new")
}

/// Concrete-only extension methods on [`ServerState`] for `beichen-mobs`
/// (`impl MobOps for ServerState`, zero generics).
pub trait MobOps {
    fn mob_ai(&self) -> &MobAiScratch;
    fn mob_ai_mut(&mut self) -> &mut MobAiScratch;
    fn uuid_known_in_level(&self, level: LevelId, uuid: Uuid) -> bool;
    fn flush_sounds(&mut self);
    fn flush_damage_and_heals(&mut self);
    fn flush_entity_effects(&mut self);
    fn drain_spawn_requests(&mut self);
}

impl MobOps for ServerState {
    #[inline]
    fn mob_ai(&self) -> &MobAiScratch {
        self.worlds
            .mob_ai
            .get::<MobAiScratch>()
            .expect("MobAiScratch installed")
    }

    #[inline]
    fn mob_ai_mut(&mut self) -> &mut MobAiScratch {
        self.worlds
            .mob_ai
            .get_mut::<MobAiScratch>()
            .expect("MobAiScratch installed")
    }

    fn uuid_known_in_level(&self, level: LevelId, uuid: Uuid) -> bool {
        self.level(level).entities.uuid_loaded(uuid)
            || beichen_gameplay_world::entity_core::online_player_uuid_in_level(
                &self.players.player_uuid_index,
                &self.players.players,
                level,
                uuid,
            )
    }

    #[inline]
    fn flush_sounds(&mut self) {
        (upcalls().flush_sounds)(self);
    }

    #[inline]
    fn flush_damage_and_heals(&mut self) {
        (upcalls().flush_damage_and_heals)(self);
    }

    #[inline]
    fn flush_entity_effects(&mut self) {
        (upcalls().flush_entity_effects)(self);
    }

    #[inline]
    fn drain_spawn_requests(&mut self) {
        (upcalls().drain_spawn_requests)(self);
    }
}
