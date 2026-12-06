//! Chest GUI ownership and team-shared inventory state.
//!
//! Pure Rust state with zero `wasmtime` dependency so inventory and server
//! ticking can synchronize team inventories directly against `PlayerSet` +
//! `GuiState`.

use std::sync::Arc;

use beichen_menu::{Menu, MenuKind};
use rustc_hash::FxHashMap;

use crate::domains::PlayerSet;

pub struct OpenGui {
    pub container: i32,
    pub plugin: Arc<str>,
    pub instance: u64,
}

#[derive(Default)]
pub struct GuiState {
    pub open_guis: FxHashMap<i32, OpenGui>,
    pub next_instance: u64,
    pub team_inventories: FxHashMap<uuid::Uuid, Vec<mc_protocol::item::Slot>>,
}

impl GuiState {
    pub fn open(&mut self, player: i32, container: i32, plugin: Arc<str>) {
        self.next_instance += 1;
        self.open_guis
            .insert(player, OpenGui { container, plugin, instance: self.next_instance });
    }

    pub fn get(&self, player: i32, container: i32) -> Option<&OpenGui> {
        self.open_guis.get(&player).filter(|gui| gui.container == container)
    }

    /// Release this player's ownership entry for `menu`.
    pub fn close(&mut self, player: i32, menu: &Menu) -> Option<OpenGui> {
        let std::collections::hash_map::Entry::Occupied(open) = self.open_guis.entry(player) else {
            return None;
        };
        if open.get().container != menu.id {
            return None;
        }
        Some(open.remove())
    }
}

/// Synchronize a `MenuKind::TeamInventory` viewer's `menu.locals` with the
/// authoritative team inventory store in `guis`.
pub fn team_inventory_sync_on(players: &mut PlayerSet, guis: &mut GuiState, player: i32, refresh: bool) {
    let Some(menu) = players.players.get_mut(&player).and_then(|p| p.open_menu.as_mut()) else {
        return;
    };
    let MenuKind::TeamInventory { team, .. } = menu.kind else {
        return;
    };
    if guis.get(player, menu.id).is_none() {
        return;
    }
    if refresh {
        if let Some(store) = guis.team_inventories.get(&team) {
            for (slot, stored) in menu.locals.iter_mut().zip(store) {
                if *slot != *stored {
                    slot.clone_from(stored);
                }
            }
            for slot in menu.locals.iter_mut().skip(store.len()) {
                slot.0 = None;
            }
        }
    } else {
        let store = guis.team_inventories.entry(team).or_default();
        if store.len() < menu.locals.len() {
            store.resize(menu.locals.len(), mc_protocol::item::Slot(None));
        }
        for (slot, live) in store.iter_mut().zip(&menu.locals) {
            if *slot != *live {
                slot.clone_from(live);
            }
        }
    }
}
