//! `inventory` interface — `Inventory` access moved from
//! `modes/meetups/host.rs`. Empty slots round-trip as zero-length
//! `item-stack` lists (air), so `get-contents`/`set-contents` keep their
//! indices.

use mc_protocol::item::{ItemStack, Slot};

use super::super::ctx::{ServerCtx, eid_by_any, stack_from_bytes, stack_to_bytes, uuid_by_any};
use super::Api;
use beichen_player::conn::ConnExt;
use beichen_state::hooks::HostOps;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use wit::types as wt;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// The empty stack (`count == 0` / air) — the `get-contents` filler.
fn air_stack() -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::AIR,
        count: 0,
        patch: Default::default(),
    }
}

impl Api<'_> {
    /// `EnderItems` as 27 wire slots, air where empty (`ender-chest`).
    pub fn ender_chest_snapshot(&mut self, player: uuid::Uuid) -> Vec<ItemStack> {
        let Some(eid) = self.eid(player) else {
            return Vec::new();
        };
        let Some(p) = self.server.players().players.get(&eid) else {
            return Vec::new();
        };
        p.ender_items
            .iter()
            .map(|s| s.0.clone().unwrap_or_else(air_stack))
            .collect()
    }

    /// `set-ender-chest`: overwrite the 27 ender slots, a zero-count stack clears its slot.
    pub fn restore_ender_chest(&mut self, player: uuid::Uuid, stacks: &[ItemStack]) {
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        for (i, s) in p.ender_items.iter_mut().enumerate() {
            *s = Slot(match stacks.get(i) {
                Some(st) if st.count > 0 => Some(st.clone()),
                _ => None,
            });
        }
        self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastCurrentMenu);
    }

    /// `add-item-leftover`: `Inventory.add` (or `ContainerHelper.add` for the ender chest) with the
    /// overflow handed back. A player the host does not know keeps the whole stack.
    pub fn add_item_leftover(&mut self, player: uuid::Uuid, stack: ItemStack, ender: bool) -> Option<ItemStack> {
        let Some(eid) = self.eid(player) else {
            return Some(stack);
        };
        let left = {
            let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
                return Some(stack);
            };
            if ender {
                beichen_state::pd_slots::add_to_slots(&mut p.ender_items, stack)
            } else {
                p.inventory.add(stack)
            }
        };
        if ender {
            self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastCurrentMenu);
        } else {
            self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastInventory);
        }
        left
    }
}

impl Api<'_> {
    /// `inventory.getContents()` — clone the 46 container-0 slots in
    /// wire-slot order. Empty slots surface as `count == 0` air stacks so
    /// `restore_inventory`'s slot indexing lines up (a compacted
    /// non-empty-only vec would shift every stack left on restore).
    pub fn inventory_snapshot(&mut self, player: uuid::Uuid) -> Vec<ItemStack> {
        let Some(eid) = self.eid(player) else {
            return Vec::new();
        };
        let Some(p) = self.server.players().players.get(&eid) else {
            return Vec::new();
        };
        p.inventory
            .slots
            .iter()
            .map(|s| s.0.clone().unwrap_or_else(air_stack))
            .collect()
    }

    /// `sendBack` restore — write all 46 slots; missing indices and
    /// `count <= 0` snapshot entries restore as empty slots.
    pub fn restore_inventory(&mut self, player: uuid::Uuid, stacks: &[ItemStack]) {
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        let selected_slot = 36 + p.inventory.selected.clamp(0, 8) as usize;
        let mut any_changed = false;
        let mut equip_changed = false;
        for (i, s) in p.inventory.slots.iter_mut().enumerate() {
            let next = Slot(match stacks.get(i) {
                Some(st) if st.count > 0 => Some(st.clone()),
                _ => None,
            });
            if *s != next {
                *s = next;
                p.inventory.dirty.insert(i);
                any_changed = true;
                if (5..=8).contains(&i) || i == 45 || i == selected_slot {
                    equip_changed = true;
                }
            }
        }
        if equip_changed {
            p.equipment_dirty = true;
        }
        if any_changed {
            self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastCurrentMenu);
        }
    }

    /// `inventory.getItem(slot)` — flat 0..46 read.
    pub fn inventory_slot(&mut self, player: uuid::Uuid, slot: usize) -> Option<ItemStack> {
        let eid = self.eid(player)?;
        self.server
            .players().players
            .get(&eid)?
            .inventory
            .slots
            .get(slot)?
            .0
            .clone()
    }

    /// `Player.getInventory().getItemInMainHand()` — `LivingEntity.getMainHandItem`
    /// (`LivingEntity`) reading the selected hotbar slot
    /// (`Inventory.getSelectedSlot`, `Inventory`), flat slot
    /// `36 + selected`. None for an empty hand or an unknown player.
    pub fn held_item(&mut self, player: uuid::Uuid) -> Option<ItemStack> {
        let eid = self.eid(player)?;
        let p = self.server.players().players.get(&eid)?;
        p.inventory
            .slots
            .get(36 + p.inventory.selected.max(0) as usize)?
            .0
            .clone()
    }

    /// `inventory.setItem(slot, stack)` — flat 0..46 write.
    pub fn set_inventory_slot(
        &mut self,
        player: uuid::Uuid,
        slot: usize,
        stack: Option<ItemStack>,
    ) {
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        if slot >= p.inventory.slots.len() {
            return;
        }
        p.inventory.slots[slot] = Slot(stack);
        p.inventory.dirty.insert(slot);
        p.equipment_dirty = true;
        self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastCurrentMenu);
    }

    /// `inventory.setHeldItemSlot` — `SetHeldSlot` + `Inventory.selected`.
    pub fn set_held_slot(&mut self, player: uuid::Uuid, slot: i32) {
        use mc_protocol::packets::play_clientbound_world as wp;
        let Some(eid) = self.eid(player) else { return };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return;
        };
        p.inventory.selected = slot.clamp(0, 8);
        p.conn.send(wp::SetHeldSlot::ID, &wp::SetHeldSlot { slot });
    }

    /// `inventory.remove(Material)` — sweep every slot whose item name
    /// matches (bare or namespaced). Returns stacks removed.
    pub fn remove_items(&mut self, player: uuid::Uuid, names: &[&str]) -> usize {
        let Some(eid) = self.eid(player) else {
            return 0;
        };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return 0;
        };
        let mut removed = 0;
        for s in p.inventory.slots.iter_mut() {
            if let Some(st) = &s.0 {
                let n = st.item.name();
                if names.iter().any(|w| {
                    n == *w
                        || (n.len() > w.len()
                            && n.as_bytes()[n.len() - w.len() - 1] == b':'
                            && n.ends_with(*w))
                }) {
                    removed += 1;
                    *s = Slot(None);
                }
            }
        }
        if removed > 0 {
            p.inventory.dirty.extend(0usize..46);
            p.equipment_dirty = true;
            self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastCurrentMenu);
        }
        removed
    }

    /// PDC parity — drop stacks whose `custom_data` NBT carries `key == id`.
    pub fn remove_items_with_id(&mut self, player: uuid::Uuid, key: &str, id: &str) -> usize {
        let Some(eid) = self.eid(player) else {
            return 0;
        };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return 0;
        };
        let mut removed = 0;
        for s in p.inventory.slots.iter_mut() {
            if let Some(st) = &s.0 {
                if beichen_plugin_types::items::custom_item_id(st, key) == Some(id) {
                    removed += 1;
                    *s = Slot(None);
                }
            }
        }
        if removed > 0 {
            p.inventory.dirty.extend(0usize..46);
            p.equipment_dirty = true;
            self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastCurrentMenu);
        }
        removed
    }

    /// KNOCKBACK_OFF / COLD_WEAPONS sweep — remove listed enchantments from
    /// `enchantments` and `stored_enchantments`; a fully stripped book
    /// downgrades to `minecraft:book` (Java strip rule).
    pub fn strip_enchants(&mut self, player: uuid::Uuid, enchants: &[&str]) -> usize {
        let Some(eid) = self.eid(player) else {
            return 0;
        };
        let Some(p) = self.server.players_mut().players.get_mut(&eid) else {
            return 0;
        };
        let mut touched = 0;
        for s in p.inventory.slots.iter_mut() {
            if let Some(st) = &mut s.0 {
                if mc_loot::strip_named_enchants(st, enchants) {
                    touched += 1;
                }
            }
        }
        if touched > 0 {
            p.inventory.dirty.extend(0usize..46);
            p.equipment_dirty = true;
            self.server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastCurrentMenu);
        }
        touched
    }

    /// `ItemStack.addUnsafeEnchantment(enchant, level + 1)` on the stack in flat slot
    /// `slot` (`ScenUpgradesScen.upgradeOneRandomEnchant`, R67): see [`add_enchant_level_on`].
    /// Returns the new level, or `0` with nothing written.
    pub fn add_enchant_level(&mut self, player: uuid::Uuid, slot: usize, enchant: &str) -> i32 {
        let Some(eid) = self.eid(player) else {
            return 0;
        };
        add_enchant_level_on(self.server, eid, slot, enchant)
    }
}

/// `ItemStack.addUnsafeEnchantment(enchant, level + 1)` on the stack in flat slot `slot` of the
/// player `eid` (`ScenUpgradesScen.upgradeOneRandomEnchant`, R67). Returns the new level, or `0`
/// with nothing written when the slot is empty, out of range, or the enchantment does not apply.
/// A write is reconciled through the active container's shared synchronizer,
/// so component changes cannot reset another open window or its cursor.
pub fn add_enchant_level_on(server: &mut dyn HostOps, eid: i32, slot: usize, enchant: &str) -> i32 {
    let new_level = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else {
            return 0;
        };
        let Some(slot_ref) = p.inventory.slots.get_mut(slot) else {
            return 0;
        };
        let Some(mut stack) = slot_ref.0.clone() else {
            return 0;
        };
        let level = mc_loot::enchantment_level(&stack, enchant);
        let new_level = mc_loot::add_enchantment(&mut stack, enchant, level + 1);
        if new_level > 0 {
            slot_ref.0 = Some(stack);
            p.inventory.dirty.insert(slot);
            p.equipment_dirty = true;
        }
        new_level
    };
    if new_level > 0 {
        server.menu_sync(eid, beichen_state::hooks::MenuSyncOp::BroadcastCurrentMenu);
    }
    new_level
}

/// A bare 1-count stone stand-in for a guest that passes an empty stack —
/// never written to a slot, only patched and handed back.
fn empty_stack() -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name("minecraft:air").unwrap_or(mc_data::item::Item::AIR),
        count: 1,
        patch: Default::default(),
    }
}

/// Fast-path header peek for wire-encoded `ItemStack` bytes: reads `VarInt(count)` and
/// `VarInt(item_id)` without decoding full `DataComponentPatch` / NBT payloads.
#[inline]
fn peek_stack_header(bytes: &[u8]) -> Option<(i32, mc_data::item::Item)> {
    use mc_protocol::{Decode, VarInt};
    if bytes.is_empty() {
        return None;
    }
    let mut r = bytes;
    let count = VarInt::decode(&mut r).ok()?.0;
    if count <= 0 {
        return None;
    }
    let id = VarInt::decode(&mut r).ok()?.0;
    if id < 0 || (id as usize) >= mc_data::item::Item::count() {
        return None;
    }
    if r.len() < 2 {
        return None;
    }
    Some((count, mc_data::item::Item(id as u16)))
}

impl wit::inventory::Host for ServerCtx {
    fn add_item(&mut self, player: wt::PlayerId, stack: wt::ItemStack) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        if let Some(stack) = stack_from_bytes(&stack) {
            api.give_item(uuid, stack);
        }
        Ok(())
    }

    fn equip_armor(&mut self, player: wt::PlayerId, slot: String, stack: wt::ItemStack) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        if let Some(stack) = stack_from_bytes(&stack) {
            api.equip_armor(uuid, &slot, stack);
        }
        Ok(())
    }

    fn get_contents(&mut self, player: wt::PlayerId) -> R<Vec<wt::ItemStack>> {
        let started = beichen_plugin_host::stats::clock();
        let out = {
            let api = self.api()?;
            eid_by_any(api.server, &player)
                .and_then(|(eid, _)| api.server.players().players.get(&eid))
                .map(|p| {
                    p.inventory
                        .slots
                        .iter()
                        .map(|s| s.0.as_ref().map_or_else(Vec::new, stack_to_bytes))
                        .collect()
                })
                .unwrap_or_default()
        };
        beichen_plugin_host::stats::import(&self.plugin, "inventory.get_contents", started);
        Ok(out)
    }

    fn set_contents(&mut self, player: wt::PlayerId, stacks: Vec<wt::ItemStack>) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let stacks: Vec<ItemStack> = stacks
            .iter()
            .map(|b| stack_from_bytes(b).unwrap_or_else(air_stack))
            .collect();
        api.restore_inventory(uuid, &stacks);
        Ok(())
    }

    fn get_item(&mut self, player: wt::PlayerId, slot: u32) -> R<Option<wt::ItemStack>> {
        let started = beichen_plugin_host::stats::clock();
        let out = {
            let api = self.api()?;
            eid_by_any(api.server, &player)
                .and_then(|(eid, _)| api.server.players().players.get(&eid))
                .and_then(|p| p.inventory.slots.get(slot as usize))
                .and_then(|s| s.0.as_ref())
                .map(stack_to_bytes)
        };
        beichen_plugin_host::stats::import(&self.plugin, "inventory.get_item", started);
        Ok(out)
    }

    fn set_item(&mut self, player: wt::PlayerId, slot: u32, stack: Option<wt::ItemStack>) -> R<()> {
        let started = beichen_plugin_host::stats::clock();
        {
            let mut api = self.api()?;
            if let Some(uuid) = uuid_by_any(api.server, &player) {
                let stack = stack.as_deref().and_then(stack_from_bytes);
                api.set_inventory_slot(uuid, slot as usize, stack);
            }
        }
        beichen_plugin_host::stats::import(&self.plugin, "inventory.set_item", started);
        Ok(())
    }

    fn remove_item_count(&mut self, player: wt::PlayerId, item: String, count: i32) -> R<i32> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(0);
        };
        Ok(api.remove_item_count(uuid, &item, count))
    }

    fn set_held_item_slot(&mut self, player: wt::PlayerId, slot: i32) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.set_held_slot(uuid, slot);
        Ok(())
    }

    fn remove_items(&mut self, player: wt::PlayerId, names: Vec<String>) -> R<u32> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(0);
        };
        let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        Ok(api.remove_items(uuid, &refs) as u32)
    }

    fn remove_items_with_id(&mut self, player: wt::PlayerId, key: String, id: String) -> R<u32> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(0);
        };
        Ok(api.remove_items_with_id(uuid, &key, &id) as u32)
    }

    // --- item construction helpers (Bukkit `ItemMeta` / PDC) -------------

    /// `new ItemStack(Material, count)`.
    fn make_item(&mut self, item: String, count: i32) -> R<Option<wt::ItemStack>> {
        let Some(entry) = mc_data::item::Item::from_name(&item) else {
            return Ok(None);
        };
        Ok(Some(stack_to_bytes(&ItemStack {
            item: entry,
            count: count.max(0),
            patch: Default::default(),
        })))
    }

    fn item_name(&mut self, stack: wt::ItemStack) -> R<Option<String>> {
        Ok(peek_stack_header(&stack).map(|(_, item)| item.name().to_string()))
    }

    fn set_item_name(&mut self, stack: wt::ItemStack, name: wt::Text) -> R<wt::ItemStack> {
        let mut stack = stack_from_bytes(&stack).unwrap_or_else(empty_stack);
        let parsed = self.json_text_memo(&name);
        stack.patch.custom_name(parsed);
        Ok(stack_to_bytes(&stack))
    }

    fn set_item_lore(&mut self, stack: wt::ItemStack, lines: Vec<wt::Text>) -> R<wt::ItemStack> {
        let mut stack = stack_from_bytes(&stack).unwrap_or_else(empty_stack);
        let lore: Vec<mc_protocol::Text> = lines
            .iter()
            .map(|l| self.json_text_memo(l))
            .collect();
        stack
            .patch
            .set(mc_data::components::LORE, mc_protocol::item::DataComponent::Lore(lore));
        Ok(stack_to_bytes(&stack))
    }

    /// `PersistentDataContainer#set(key, STRING, value)` — the `custom_data`
    /// component is a free-form NBT compound, so the entry is a plain string
    /// tag.
    fn set_item_pdc(
        &mut self,
        stack: wt::ItemStack,
        key: String,
        value: String,
    ) -> R<wt::ItemStack> {
        let mut stack = stack_from_bytes(&stack).unwrap_or_else(empty_stack);
        let mut compound = match stack.patch.get(mc_data::components::CUSTOM_DATA) {
            Some(mc_protocol::item::DataComponent::Nbt(mc_nbt::Tag::Compound(c))) => c.clone(),
            _ => mc_nbt::Compound::new(),
        };
        compound.put_str(key.clone(), value.clone());
        stack.patch.set(mc_data::components::CUSTOM_DATA,
            mc_protocol::item::DataComponent::Nbt(mc_nbt::Tag::Compound(compound)),
        );
        Ok(stack_to_bytes(&stack))
    }

    fn get_item_pdc(&mut self, stack: wt::ItemStack, key: String) -> R<Option<String>> {
        let Some(stack) = stack_from_bytes(&stack) else {
            return Ok(None);
        };
        Ok(match stack.patch.get(mc_data::components::CUSTOM_DATA) {
            Some(mc_protocol::item::DataComponent::Nbt(mc_nbt::Tag::Compound(c))) => {
                c.get_str(&key).map(|s| s.to_string())
            }
            _ => None,
        })
    }

    /// `SkullMeta#setPlayerProfile` — the `profile` component's `name`.
    fn set_item_skull_owner(
        &mut self,
        stack: wt::ItemStack,
        skin_owner: String,
    ) -> R<wt::ItemStack> {
        let mut stack = stack_from_bytes(&stack).unwrap_or_else(empty_stack);
        stack.patch.set(mc_data::components::PROFILE,
            mc_protocol::item::DataComponent::Profile(mc_protocol::item::ResolvableProfile::named(
                &skin_owner,
            )),
        );
        Ok(stack_to_bytes(&stack))
    }

    /// `ItemMeta#setFood` + `setConsumable` — the two components that make a
    /// stack edible.
    fn set_item_edible(
        &mut self,
        stack: wt::ItemStack,
        nutrition: i32,
        saturation: f32,
        eat_seconds: f32,
    ) -> R<wt::ItemStack> {
        let mut stack = stack_from_bytes(&stack).unwrap_or_else(empty_stack);
        let (nutrition, saturation, eat_seconds) = plugin_edible(nutrition, saturation, eat_seconds);
        stack.patch.set(mc_data::components::FOOD,
            mc_protocol::item::DataComponent::Food {
                nutrition,
                saturation,
                can_always_eat: false,
            },
        );
        stack.patch.set(mc_data::components::CONSUMABLE,
            mc_protocol::item::DataComponent::Consumable(mc_protocol::item::Consumable {
                consume_seconds: eat_seconds,
                // `ItemUseAnimation.EAT`
                animation: 0,
                // `SoundEvents.ENTITY_GENERIC_EAT` — what a food item plays.
                sound: mc_protocol::item::SoundEvent::named("minecraft:entity.generic.eat"),
                has_consume_particles: true,
                effects: Vec::new(),
            }),
        );
        Ok(stack_to_bytes(&stack))
    }

    fn strip_enchants(&mut self, player: wt::PlayerId, enchants: Vec<String>) -> R<u32> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(0);
        };
        let refs: Vec<&str> = enchants.iter().map(|s| s.as_str()).collect();
        Ok(api.strip_enchants(uuid, &refs) as u32)
    }

    fn add_enchant_level(&mut self, player: wt::PlayerId, slot: u32, enchant: String) -> R<i32> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(0);
        };
        Ok(api.add_enchant_level(uuid, slot as usize, &enchant))
    }

    fn ender_chest(&mut self, player: wt::PlayerId) -> R<Vec<wt::ItemStack>> {
        let api = self.api()?;
        Ok(eid_by_any(api.server, &player)
            .and_then(|(eid, _)| api.server.players().players.get(&eid))
            .map(|p| {
                p.ender_items
                    .iter()
                    .map(|s| s.0.as_ref().map_or_else(Vec::new, stack_to_bytes))
                    .collect()
            })
            .unwrap_or_default())
    }

    fn set_ender_chest(&mut self, player: wt::PlayerId, stacks: Vec<wt::ItemStack>) -> R<()> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        let stacks: Vec<ItemStack> = stacks
            .iter()
            .map(|b| stack_from_bytes(b).unwrap_or_else(air_stack))
            .collect();
        api.restore_ender_chest(uuid, &stacks);
        Ok(())
    }

    fn add_item_leftover(&mut self, player: wt::PlayerId, stack: wt::ItemStack, ender: bool) -> R<Option<wt::ItemStack>> {
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(Some(stack));
        };
        let Some(stack_value) = stack_from_bytes(&stack) else {
            return Ok(None);
        };
        Ok(api.add_item_leftover(uuid, stack_value, ender).as_ref().map(stack_to_bytes))
    }

    fn offline_storage(&mut self, uuid: String, ender: bool) -> R<Vec<wt::ItemStack>> {
        let api = self.api()?;
        let Some(uuid) = beichen_state::pd_slots::offline_uuid(api.server.players(), &uuid) else {
            return Ok(Vec::new());
        };
        let dir = api.server.overworld().world.dir.clone();
        let pd = beichen_world::playerdata::read_player_data(&dir, &uuid);
        Ok(beichen_state::pd_slots::storage(&pd, ender)
            .iter()
            .map(|slot| slot.0.as_ref().map_or_else(|| stack_to_bytes(&air_stack()), stack_to_bytes))
            .collect())
    }

    fn set_offline_storage(&mut self, uuid: String, ender: bool, stacks: Vec<wt::ItemStack>) -> R<bool> {
        let api = self.api()?;
        let Some(uuid) = beichen_state::pd_slots::offline_uuid(api.server.players(), &uuid) else {
            return Ok(false);
        };
        let dir = api.server.overworld().world.dir.clone();
        // A read-modify-write must not start from an empty player when the file cannot be read (it would replace the only copy).
        let Ok(mut pd) = beichen_world::playerdata::load_player_data(&dir, &uuid) else { return Ok(false) };
        let slots: Vec<Slot> = stacks.iter().map(|b| Slot(stack_from_bytes(b).filter(|s| !s.is_empty()))).collect();
        beichen_state::pd_slots::set_storage(&mut pd, ender, &slots);
        Ok(beichen_world::playerdata::write_player_data(&dir, &uuid, &pd).is_ok())
    }

    fn add_offline_storage(&mut self, uuid: String, ender: bool, stack: wt::ItemStack) -> R<Option<wt::ItemStack>> {
        let api = self.api()?;
        let Some(uuid) = beichen_state::pd_slots::offline_uuid(api.server.players(), &uuid) else {
            return Ok(Some(stack));
        };
        let Some(stack_value) = stack_from_bytes(&stack) else {
            return Ok(None);
        };
        let dir = api.server.overworld().world.dir.clone();
        let Ok(mut pd) = beichen_world::playerdata::load_player_data(&dir, &uuid) else { return Ok(Some(stack)) };
        let left = beichen_state::pd_slots::add_offline(&mut pd, ender, stack_value);
        if beichen_world::playerdata::write_player_data(&dir, &uuid, &pd).is_err() {
            return Ok(Some(stack));
        }
        Ok(left.as_ref().map(stack_to_bytes))
    }

    fn item_id(&mut self, stack: wt::ItemStack) -> R<String> {
        Ok(peek_stack_header(&stack)
            .map(|(_, item)| item.name().to_string())
            .unwrap_or_default())
    }

    fn item_count(&mut self, stack: wt::ItemStack) -> R<i32> {
        Ok(peek_stack_header(&stack).map_or(0, |(count, _)| count))
    }

    /// `Player.getInventory().getItemInMainHand()` (R77) — the selected hotbar slot
    /// (`LivingEntity`, `Inventory`).
    fn held_item(&mut self, player: wt::PlayerId) -> R<Option<wt::ItemStack>> {
        let api = self.api()?;
        Ok(eid_by_any(api.server, &player)
            .and_then(|(eid, _)| api.server.players().players.get(&eid))
            .and_then(|p| p.inventory.slots.get(36 + p.inventory.selected.max(0) as usize))
            .and_then(|s| s.0.as_ref())
            .map(stack_to_bytes))
    }
}

fn text_to_json_value(t: &mc_protocol::text::Text) -> serde_json::Value {
    use mc_protocol::text::TextContent;
    let mut map = serde_json::Map::new();
    match &t.content {
        TextContent::Text(s) => {
            map.insert("text".into(), serde_json::Value::String(s.clone()));
        }
        TextContent::Translatable { key, fallback, .. } => {
            map.insert("translate".into(), serde_json::Value::String(key.clone()));
            if let Some(fb) = fallback {
                map.insert("fallback".into(), serde_json::Value::String(fb.clone()));
            }
        }
        _ => {
            map.insert("text".into(), serde_json::Value::String(String::new()));
        }
    }
    if let Some(color) = t.style.color {
        map.insert("color".into(), serde_json::Value::String(color.serialize()));
    }
    if let Some(v) = t.style.bold {
        map.insert("bold".into(), serde_json::Value::Bool(v));
    }
    if let Some(v) = t.style.italic {
        map.insert("italic".into(), serde_json::Value::Bool(v));
    }
    if let Some(v) = t.style.underlined {
        map.insert("underlined".into(), serde_json::Value::Bool(v));
    }
    if let Some(v) = t.style.strikethrough {
        map.insert("strikethrough".into(), serde_json::Value::Bool(v));
    }
    if let Some(v) = t.style.obfuscated {
        map.insert("obfuscated".into(), serde_json::Value::Bool(v));
    }
    if !t.extra.is_empty() {
        map.insert(
            "extra".into(),
            serde_json::Value::Array(t.extra.iter().map(text_to_json_value).collect()),
        );
    }
    serde_json::Value::Object(map)
}

impl beichen_plugin_host::item_meta::beichenmc::item_meta::item_meta::Host for ServerCtx {
    fn get_item_name(&mut self, stack: Vec<u8>) -> R<Option<String>> {
        beichen_plugin_host::stats::name_host_call("item_meta.get_item_name");
        let Some(stack) = stack_from_bytes(&stack) else {
            return Ok(None);
        };
        let found = stack.patch.added().iter().find_map(|(id, dc)| {
            if *id == mc_protocol::item::comp::CUSTOM_NAME
                && let mc_protocol::item::DataComponent::Component(t) = dc
            {
                Some(text_to_json_value(t).to_string())
            } else {
                None
            }
        });
        Ok(found)
    }
}

/// The `food` / `consumable` numbers of `set-item-edible` as the item codecs accept them (`FoodProperties.DIRECT_CODEC`,
/// `Consumable.CODEC`): nutrition is a non-negative int, `consume_seconds` a non-negative float, and a NaN or infinite
/// value would be stored in the stack (and so in every inventory, chest and save that holds it). The creative-slot path
/// already refuses these (`Slot::decode_untrusted`); here NaN becomes 0 and an infinity the nearest finite bound
/// (`mth::clamp_finite`). Saturation is a plain `Codec.FLOAT` in vanilla, so a finite value, negative included, is kept.
fn plugin_edible(nutrition: i32, saturation: f32, eat_seconds: f32) -> (i32, f32, f32) {
    let saturation = if saturation.is_finite() {
        saturation
    } else {
        mc_rules::mth::clamp_finite(saturation, 0.0, f32::MAX)
    };
    (nutrition.max(0), saturation, mc_rules::mth::clamp_finite(eat_seconds, 0.0, f32::MAX))
}

#[cfg(test)]
mod edible_tests {
    use super::plugin_edible;

    #[test]
    fn edible_numbers_are_finite_and_non_negative() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let (n, s, e) = plugin_edible(-4, bad, bad);
            assert_eq!(n, 0);
            assert!(s.is_finite() && e.is_finite() && e >= 0.0, "{bad}: {s} {e}");
        }
        assert_eq!(plugin_edible(4, 2.5, 1.6), (4, 2.5, 1.6));
        assert_eq!(plugin_edible(4, -1.0, 0.0), (4, -1.0, 0.0));
    }
}
