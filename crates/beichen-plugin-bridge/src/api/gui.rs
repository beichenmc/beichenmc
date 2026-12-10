//! Chest GUIs on the server's menu machinery. Ownership lives with the
//! active container, outside the plugin contexts, so a hostcall can remove
//! it even while the guest host is unavailable.

use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;

use super::super::ctx::{ServerCtx, stack_from_bytes, stack_to_bytes, uuid_by_any};
use super::Api;
use beichen_player::conn::ConnExt;
use std::sync::Arc;

use beichen_state::hooks::HostOps;

pub(crate) use beichen_state::gui::OpenGui;

/// The team store has no dependency on an active WASM call window.
///
/// `refresh`: copy the store into this viewer's `menu.locals` (the per-tick sync
/// and the start of an accepted click — a viewer always clicks against the store,
/// never its own older frame). Otherwise: copy the viewer's accepted `menu.locals`
/// into the store, which is the write-through every mutation path ends with. A
/// close never calls this (see [`GuiState::close`]).
pub fn team_inventory_sync(server: &mut dyn HostOps, player: i32, refresh: bool) {
    server.team_inventory_sync(player, refresh);
}

use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use wit::types as wt;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

impl Api<'_> {
    /// `player.openInventory(SimpleMenu)` — generic 9x`rows` GUI on the
    /// server-side menu machinery: `MenuKind::Gui` locals + OpenScreen +
    /// full container content push (`ServerPlayer.openMenu` parity). The
    /// container id is recorded per plugin so clicks/`set-item`/`close`
    /// can be attributed to this plugin's menu.
    pub fn open_gui(
        &mut self,
        player: uuid::Uuid,
        title: &Text,
        items: &[(i32, ItemStack)],
        rows: i32,
    ) {
        self.open_menu(player, title, rows, |id, rows| {
            beichen_menu::menus::gui_menu(id, rows, items)
        });
    }

    /// `player.openInventory(holderInventory)` — the free-placement
    /// `generic_9xN` menu (`MenuKind::FreeGui`, `free_gui_menu`): the same
    /// OpenScreen and content push as [`Self::open_gui`], but the top grid
    /// takes ordinary item movement; the guest answers each click through
    /// its GUI click event.
    pub fn open_free_gui(
        &mut self,
        player: uuid::Uuid,
        title: &Text,
        items: &[(i32, ItemStack)],
        rows: i32,
    ) {
        self.open_menu(player, title, rows, |id, rows| {
            beichen_menu::menus::free_gui_menu(id, rows, items, &[])
        });
    }

    /// [`Self::open_free_gui`] with vanilla slot kinds on the listed grid slots (`open-free-slots`).
    pub fn open_free_gui_slots(
        &mut self,
        player: uuid::Uuid,
        title: &Text,
        items: &[(i32, ItemStack)],
        rows: i32,
        kinds: &[(usize, beichen_menu::SlotKind)],
    ) {
        self.open_menu(player, title, rows, |id, rows| {
            beichen_menu::menus::free_gui_menu(id, rows, items, kinds)
        });
    }

    /// `player.openInventory(teamInventory)` — the shared `MenuKind::TeamInventory`
    /// holder of `team` (`team_inventory_menu`). The store is authoritative: an
    /// existing store seeds the menu (and a team with none gets one from the
    /// guest's `items`), every accepted mutation writes through, and no close
    /// writes a viewer's cache back (see [`GuiState::close`]). Java parity:
    /// `TeamInventoryScen.openTeamInventory` hands every viewer the team's own live
    /// `Inventory` (`UhcTeam.teamInventory`), so there is no per-viewer copy to
    /// write back either.
    pub fn open_team_inventory(
        &mut self,
        player: uuid::Uuid,
        team: &str,
        title: &Text,
        items: &[(i32, ItemStack)],
        rows: i32,
    ) {
        let team = team_holder_id(self.plugin, team);
        let stored: Vec<(i32, ItemStack)> = self
            .server
            .plugin_guis()
            .team_inventories
            .get(&team)
            .map(|slots| team_store_items(slots))
            .unwrap_or_else(|| items.to_vec());
        self.open_menu(player, title, rows, |id, rows| {
            beichen_menu::menus::team_inventory_menu(id, team, rows, &stored)
        });
        // First open of a team: create its store from the grid, so `gui.team-inventory`
        // is current from the start and no close has to create it. With an existing
        // store this copies the seeded grid back unchanged.
        if let Some(eid) = self.eid(player) {
            team_inventory_sync(self.server, eid, false);
        }
    }

    /// `UhcTeam.team_inventory` — the team's live stored slots, current as of the
    /// last accepted mutation (every click/`set-item` writes through; a close
    /// does not touch the store). Non-empty slots only; empty for a team no
    /// viewer opened.
    pub fn team_inventory(&self, team: &str) -> Vec<(i32, ItemStack)> {
        self.server
            .plugin_guis()
            .team_inventories
            .get(&team_holder_id(self.plugin, team))
            .map(|slots| team_store_items(slots))
            .unwrap_or_default()
    }

    /// Shared body of the chest-style opens: `build(container_id, rows)` makes
    /// the menu with `rows` clamped to 1..=6, then the OpenScreen and full
    /// content push, recording the container as this plugin's GUI.
    fn open_menu(
        &mut self,
        player: uuid::Uuid,
        title: &Text,
        rows: i32,
        build: impl FnOnce(i32, i32) -> beichen_menu::Menu,
    ) {
        let Some(eid) = self.eid(player) else { return };
        // `ServerPlayer.openMenu` closes the open menu first (`ServerPlayer`). With none open, the inventory
        // cursor goes back into the inventory first, so the new screen and a later close leave it alone.
        self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::CloseOpenMenuForReplace);
        self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::ReturnCursorToInventory);
        let rows = rows.clamp(1, 6);
        let menu_type = mc_data::registry::protocol_id(
            "minecraft:menu",
            &format!("minecraft:generic_9x{rows}"),
        )
        .unwrap_or(rows - 1);
        let counter = self
            .server
            .players().players
            .get(&eid)
            .map(|p| p.container_counter)
            .unwrap_or(1);
        let mut menu = build(counter, rows);
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        p.container_counter = (p.container_counter % 100) + 1;
        menu.id = p.container_counter;
        let menu_id = menu.id;
        if p.conn.is_bedrock() {
            let rows_u8 = rows.clamp(1, 6) as u8;
            let title_plain = title.to_plain();
            let bx = p.pos.x.floor() as i32;
            let by = (p.pos.y.floor() as i32 + 3).clamp(-60, 315);
            let bz = p.pos.z.floor() as i32;
            let p1 = mc_data::math::BlockPos::new(bx, by, bz);
            let chest_base = mc_data::block::Block::from_name("minecraft:chest")
                .map(|b| b.default_state())
                .unwrap_or(mc_data::block::BlockState(0));
            let chest_be_type =
                mc_data::registry::protocol_id("minecraft:block_entity_type", "minecraft:chest")
                    .unwrap_or(1);
            let mut fake_positions = vec![[p1.x, p1.y, p1.z]];
            if rows_u8 > 3 {
                let p2 = mc_data::math::BlockPos::new(bx + 1, by, bz);
                fake_positions.push([p2.x, p2.y, p2.z]);
                let st1 = chest_base
                    .with_property("facing", "north")
                    .and_then(|s| s.with_property("type", "left"))
                    .unwrap_or(chest_base);
                let st2 = chest_base
                    .with_property("facing", "north")
                    .and_then(|s| s.with_property("type", "right"))
                    .unwrap_or(chest_base);
                p.conn.send(wp::BlockUpdate::ID, &wp::BlockUpdate { pos: p1, state: st1 });
                p.conn.send(wp::BlockUpdate::ID, &wp::BlockUpdate { pos: p2, state: st2 });

                let mut t1 = mc_nbt::Compound::new();
                t1.insert("pairx", mc_nbt::Tag::Int(p2.x));
                t1.insert("pairz", mc_nbt::Tag::Int(p2.z));
                t1.insert("pairlead", mc_nbt::Tag::Byte(0));
                if !title_plain.is_empty() {
                    t1.insert("CustomName", mc_nbt::Tag::String(title_plain.clone()));
                }
                let mut t2 = mc_nbt::Compound::new();
                t2.insert("pairx", mc_nbt::Tag::Int(p1.x));
                t2.insert("pairz", mc_nbt::Tag::Int(p1.z));
                t2.insert("pairlead", mc_nbt::Tag::Byte(1));
                if !title_plain.is_empty() {
                    t2.insert("CustomName", mc_nbt::Tag::String(title_plain.clone()));
                }
                p.conn.send(
                    wp::BlockEntityData::ID,
                    &wp::BlockEntityData {
                        pos: p1,
                        entity_type: chest_be_type,
                        tag: t1,
                    },
                );
                p.conn.send(
                    wp::BlockEntityData::ID,
                    &wp::BlockEntityData {
                        pos: p2,
                        entity_type: chest_be_type,
                        tag: t2,
                    },
                );
            } else {
                let st1 = chest_base
                    .with_property("facing", "north")
                    .and_then(|s| s.with_property("type", "single"))
                    .unwrap_or(chest_base);
                p.conn.send(wp::BlockUpdate::ID, &wp::BlockUpdate { pos: p1, state: st1 });
                if !title_plain.is_empty() {
                    let mut t1 = mc_nbt::Compound::new();
                    t1.insert("CustomName", mc_nbt::Tag::String(title_plain.clone()));
                    p.conn.send(
                        wp::BlockEntityData::ID,
                        &wp::BlockEntityData {
                            pos: p1,
                            entity_type: chest_be_type,
                            tag: t1,
                        },
                    );
                }
            }
            beichen_net::bedrock::record_virtual_gui_blocks(eid, p.level.0, fake_positions);
            p.conn.send_bedrock(beichen_net::BedrockOutboundEvent::OpenContainer(
                beichen_net::BedrockContainerOpenSpec {
                    window_id: menu_id as u8,
                    container_type: 0,
                    pos: [p1.x, p1.y, p1.z],
                    entity_unique_id: -1,
                    local_slot_count: menu.locals.len(),
                    java_menu_type: menu_type,
                    virtual_rows: Some(rows_u8),
                    title: title_plain,
                },
            ));
        }
        p.conn.send(
            wp::OpenScreen::ID,
            &wp::OpenScreen {
                container_id: menu.id,
                menu_type,
                title: title.clone(),
            },
        );
        p.open_menu = Some(menu);
        // Hardening: a container id wraps at 100, so an ownership entry that a close path missed
        // could be inherited by this new menu and misread as `Simple`. `close_open_menu_for_replace`
        // above removes it; prove it here instead of trusting every future open path.
        debug_assert!(
            self.server.plugin_guis().get(eid, menu_id).is_none(),
            "container id {menu_id} of player {eid} still has stale plugin GUI ownership"
        );
        self.server.plugin_guis_mut().open(eid, menu_id, Arc::from(self.plugin));
        self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastOpenMenuFull);
    }

    /// `gui.set-item` — slot write + diff resync, guarded on the open menu
    /// still being this plugin's. A `None` (zero-length) stack clears the
    /// slot.
    pub fn set_gui_item(&mut self, player: uuid::Uuid, slot: i32, stack: Option<ItemStack>) {
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players().players.get(&eid) else {
            return;
        };
        let Some(container) = p.open_menu.as_ref().map(|m| m.id) else { return };
        if self.server.plugin_guis().get(eid, container).is_none_or(|gui| gui.plugin.as_ref() != self.plugin) {
            return;
        };
        let stack = stack.unwrap_or(ItemStack {
            item: mc_data::item::Item::AIR,
            count: 0,
            patch: Default::default(),
        });
        team_inventory_sync(self.server, eid, true);
        {
            let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
                return;
            };
            let Some(menu) = p.open_menu.as_mut() else {
                return;
            };
            if menu.id != container {
                return;
            }
            let index = usize::try_from(slot).unwrap_or(usize::MAX);
            if index >= menu.slots.len()
                || !matches!(menu.slots[index].backing, beichen_menu::Backing::Local(_))
            {
                return;
            }
            beichen_menu::slot_set(menu, &mut p.inventory, index, stack);
        }
        team_inventory_sync(self.server, eid, false);
        self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastOpenMenu);
    }

    /// `gui.close` — `ServerPlayer.closeContainer` when the player's open
    /// menu is still this plugin's GUI.
    pub fn close_gui(&mut self, player: uuid::Uuid) {
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players().players.get(&eid) else {
            return;
        };
        let Some(container) = p.open_menu.as_ref().map(|m| m.id) else { return };
        if self.server.plugin_guis().get(eid, container).is_none_or(|gui| gui.plugin.as_ref() != self.plugin) {
            return;
        }
        self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::CloseOpenMenuForReplace);
    }
}

/// One WIT `gui-item` → `(slot, stack)`; a zero-length stack is the empty
/// slot (air).
fn wit_gui_item(item: wt::GuiItem) -> Option<(i32, ItemStack)> {
    let stack = stack_from_bytes(&item.stack)?;
    Some((item.slot, stack))
}

/// A restricted `open-free-slots` grid slot as the click engine's `SlotKind`. Equipment slots index
/// the `Inventory` armour list head→feet (`ArmorSlot`'s `EquipmentSlot` order: helmet 0 … boots 3).
fn wit_gui_slot(slot: wit::gui::GuiSlot) -> Option<(usize, beichen_menu::SlotKind)> {
    let kind = match slot.kind {
        wit::gui::GuiSlotKind::Armor(name) => beichen_menu::SlotKind::Armor(match name.as_str() {
            "helmet" => 0,
            "chestplate" => 1,
            "leggings" => 2,
            "boots" => 3,
            _ => return None,
        }),
        wit::gui::GuiSlotKind::Offhand => beichen_menu::SlotKind::Offhand,
        wit::gui::GuiSlotKind::Locked => beichen_menu::SlotKind::Placeholder,
    };
    Some((usize::try_from(slot.slot).ok()?, kind))
}

/// Team stores remain per plugin when two plugins choose the same team key.
fn team_holder_id(plugin: &str, team: &str) -> uuid::Uuid {
    let namespace = uuid::Uuid::new_v3(&uuid::Uuid::NAMESPACE_OID, plugin.as_bytes());
    uuid::Uuid::new_v3(&namespace, team.as_bytes())
}

/// Non-empty `(slot, stack)` entries of a team store: the seed for
/// `gui.open-team-inventory` and the `gui.team-inventory` answer.
fn team_store_items(slots: &[mc_protocol::item::Slot]) -> Vec<(i32, ItemStack)> {
    slots
        .iter()
        .enumerate()
        .filter_map(|(slot, s)| Some((i32::try_from(slot).ok()?, s.0.clone()?)))
        .filter(|(_, stack)| !stack.is_empty())
        .collect()
}

impl wit::gui::Host for ServerCtx {
    fn open(
        &mut self,
        player: wt::PlayerId,
        title: wt::Text,
        rows: i32,
        items: Vec<wt::GuiItem>,
    ) -> R<()> {
        let title = self.json_text_memo(&title);
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let items: Vec<(i32, ItemStack)> = items.into_iter().filter_map(wit_gui_item).collect();
        api.open_gui(uuid, &title, &items, rows);
        Ok(())
    }

    fn set_item(&mut self, player: wt::PlayerId, item: wt::GuiItem) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let stack = stack_from_bytes(&item.stack);
        api.set_gui_item(uuid, item.slot, stack);
        Ok(())
    }

    fn close(&mut self, player: wt::PlayerId) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.close_gui(uuid);
        Ok(())
    }

    fn open_free_slots(
        &mut self,
        player: wt::PlayerId,
        title: wt::Text,
        rows: i32,
        items: Vec<wt::GuiItem>,
        slots: Vec<wit::gui::GuiSlot>,
    ) -> R<()> {
        let title = self.json_text_memo(&title);
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let items: Vec<(i32, ItemStack)> = items.into_iter().filter_map(wit_gui_item).collect();
        let kinds: Vec<(usize, beichen_menu::SlotKind)> = slots.into_iter().filter_map(wit_gui_slot).collect();
        api.open_free_gui_slots(uuid, &title, &items, rows, &kinds);
        Ok(())
    }

    fn open_free(
        &mut self,
        player: wt::PlayerId,
        title: wt::Text,
        rows: i32,
        items: Vec<wt::GuiItem>,
    ) -> R<()> {
        let title = self.json_text_memo(&title);
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let items: Vec<(i32, ItemStack)> = items.into_iter().filter_map(wit_gui_item).collect();
        api.open_free_gui(uuid, &title, &items, rows);
        Ok(())
    }

    fn open_team_inventory(
        &mut self,
        player: wt::PlayerId,
        team: String,
        title: wt::Text,
        rows: i32,
        items: Vec<wt::GuiItem>,
    ) -> R<()> {
        let title = self.json_text_memo(&title);
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let items: Vec<(i32, ItemStack)> = items.into_iter().filter_map(wit_gui_item).collect();
        api.open_team_inventory(uuid, &team, &title, &items, rows);
        Ok(())
    }

    fn team_inventory(&mut self, team: String) -> R<Vec<wt::GuiItem>> {
        let api = self.api()?;
        Ok(api
            .team_inventory(&team)
            .into_iter()
            .map(|(slot, stack)| wt::GuiItem {
                slot,
                stack: stack_to_bytes(&stack),
            })
            .collect())
    }
}
