//! Re-exports the five disjoint state domains and concrete [`ServerState`] from `beichen-state`.

pub use beichen_state::domains::{
    DbSlot, EffectBatch, EffectQueue, PlayerSet, RuntimeServices, ServerCore, ServerState,
    StateSlot, WorldSet,
};
