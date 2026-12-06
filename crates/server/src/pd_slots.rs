//! Thin facade over `beichen_state::pd_slots` preserving `&Server` `offline_uuid`.

pub use beichen_state::pd_slots::{
    add_offline, add_to_slots, inventory_to_pd, pd_to_inventory, pd_view_flat, set_storage,
    storage,
};

use uuid::Uuid;

use crate::server::Server;

pub fn offline_uuid(server: &Server, text: &str) -> Option<Uuid> {
    beichen_state::pd_slots::offline_uuid(&server.players, text)
}
