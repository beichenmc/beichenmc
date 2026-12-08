//! Vehicle right-click handling + the chest-boat / chest-minecart container
//! menu glue.
//!
//! Vanilla anchors (26.3): `AbstractBoat.interact` (`AbstractBoat:
//! 729-739`), `AbstractChestBoat.interact`/`createMenu`,
//! `Minecart.interact` (`Minecart`), `MinecartFurnace.interact`
//! `AbstractMinecartContainer.interact`,
//! `MinecartChest.createMenu`, `ContainerEntity
//! .interactWithContainerVehicle` (`ContainerEntity`).

use crate::host::WorldOps as _;
use mc_protocol::text::Text;

use beichen_state::entity_util::InteractionResult;
use beichen_player::conn::ConnExt;
use crate::passengers;
use crate::vehicle::minecart;
use beichen_world::LevelAccess as _;

/// `Player.interactOn` on a boat/minecart (`mobs::interact::entity_interact`
/// arm).
pub fn vehicle_interact(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    entity_id: i32,
    hand: u8,
) -> InteractionResult {
    let (is_boat, cart_kind) = {
        let Some(e) = server.entity_of(entity_id) else {
            return InteractionResult::Pass;
        };
        match &e.data {
            beichen_player::entity::store::EntData::Boat(_) => (true, None),
            beichen_player::entity::store::EntData::Minecart(cart) => (false, Some(cart.kind)),
            // The TNT cart keeps the pre-M7 interaction surface (attack to
            // prime) — riding is not supported by this port.
            _ => return InteractionResult::Pass,
        }
    };
    let sneaking = server
        .players().players
        .get(&player_id)
        .map(|p| p.input_shift)
        .unwrap_or(false);

    if is_boat {
        // `AbstractBoat.interact`.
        let out_of_control = {
            let Some(e) = server.entity_of(entity_id) else { return InteractionResult::Pass };
            match &e.data {
                beichen_player::entity::store::EntData::Boat(b) => b.out_of_control_ticks,
                _ => 0.0,
            }
        };
        let mounted = if !sneaking && out_of_control < 60.0 {
            passengers::mount(server, player_id, entity_id)
        } else {
            false
        };
        if mounted {
            return InteractionResult::Success;
        }
        // `AbstractChestBoat.interact`: still having room for the
        // player keeps the PASS (the click falls through), otherwise open the
        // container.
        let is_chest = server
            .entity_of(entity_id)
            .map(|e| matches!(&e.data, beichen_player::entity::store::EntData::Boat(b) if b.is_chest()))
            .unwrap_or(false);
        if !is_chest {
            return InteractionResult::Pass;
        }
        if !sneaking && passengers::can_add_passenger(server, entity_id, player_id) {
            return InteractionResult::Pass;
        }
        return if open_chest_vehicle_menu(server, player_id, entity_id) {
            InteractionResult::Success
        } else {
            InteractionResult::Pass
        };
    }

    match cart_kind {
        Some(beichen_player::entity::vehicle::MinecartKind::Rideable) => {
            // `Minecart.interact` (Minecart): an unsneaking player
            // clicking an empty cart tries to mount. Success is SUCCESS_SERVER;
            // a refused attempt is CONSUME, not PASS, so the click does not fall
            // through to the held item. Sneaking or an occupied cart is PASS.
            let full = server
                .entity_of(entity_id)
                .map(|e| !e.passengers.is_empty())
                .unwrap_or(true);
            if sneaking || full {
                InteractionResult::Pass
            } else if passengers::mount(server, player_id, entity_id) {
                InteractionResult::SuccessServer
            } else {
                InteractionResult::Consume
            }
        }
        Some(beichen_player::entity::vehicle::MinecartKind::Furnace) => {
            // `MinecartFurnace.interact`: always SUCCESS.
            if minecart::furnace_add_fuel(server, entity_id, player_id, hand) {
                // `itemStack.consume(1, player)` (`MinecartFurnace`): creative keeps the stack.
                crate::items::consume_one(server, player_id, hand);
            }
            InteractionResult::Success
        }
        Some(
            beichen_player::entity::vehicle::MinecartKind::Chest
            | beichen_player::entity::vehicle::MinecartKind::Hopper,
        ) => {
            if open_chest_vehicle_menu(server, player_id, entity_id) {
                InteractionResult::Success
            } else {
                InteractionResult::Pass
            }
        }
        // `MinecartCommandBlock.interact`:
        // a game-master (creative + permission level
        // >= 2) gets SUCCESS (the client opens the
        // command-block UI; the server has no menu
        // for it), everyone else PASS.
        Some(beichen_player::entity::vehicle::MinecartKind::CommandBlock) => {
            let gm = server
                .players().players
                .get(&player_id)
                .map(|p| {
                    p.gamemode == beichen_player::GAMEMODE_CREATIVE
                        && p.op_level >= 2
                })
                .unwrap_or(false);
            if !gm {
                return InteractionResult::Pass;
            }
            // No `openMinecartCommandBlock` server
            // half (the client-side UI); the
            // interaction still reports SUCCESS.
            InteractionResult::Success
        }
        // `MinecartSpawner` has no `interact`
        // override — the `AbstractMinecart` default
        // (PASS; nothing mounts or opens).
        Some(beichen_player::entity::vehicle::MinecartKind::Spawner) => InteractionResult::Pass,
        // `MinecartTNT` overrides no `interact` and is not rideable, so the
        // `AbstractMinecart` default is PASS (`AbstractMinecart`).
        Some(beichen_player::entity::vehicle::MinecartKind::Tnt) => InteractionResult::Pass,
        None => InteractionResult::Pass,
    }
}

/// `ContainerEntity.interactWithContainerVehicle` →
/// `Player.openMenu(container)` for a vehicle container. Vanilla's
/// `createMenu` (`AbstractMinecartContainer`,
/// `AbstractChestBoat`) refuses a spectator while a loot table
/// is pending, then unpacks it with the opening player (`GENERATE_LOOT`).
pub fn open_chest_vehicle_menu(server: &mut beichen_state::ServerState, player_id: i32, entity_id: i32) -> bool {
    if !crate::chest_loot::can_open_pending_entity(server, entity_id, player_id) {
        crate::chest_loot::notify_spectator_cant_open(server, player_id);
        return false;
    }
    // `ServerPlayer.openMenu` (`ServerPlayer`): `if (containerMenu != inventoryMenu) closeContainer()`
    // runs before `createMenu`, which unpacks the loot table and reads the contents. The client gets the close,
    // then `doCloseContainer` runs the old menu's `removed` write-back, so the new menu sees it.
    if let Some(old) = server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).map(|m| m.id) {
        if let Some(p) = server.players().players.get(&player_id) {
            use beichen_player::conn::ConnExt;
            use mc_protocol::packets::play_clientbound_world as wp;
            p.conn.send(wp::ContainerClose::ID, &wp::ContainerClose { container_id: old });
        }
        crate::inventory::handle_container_close(server, player_id, old);
    }
    crate::chest_loot::unpack_entity_loot_table(server, entity_id, Some(player_id));
    // `MinecartHopper.createMenu` returns `HopperMenu` (`MinecartHopper`),
    // not a `ChestMenu` sized to the cart's storage.
    let (items, type_key, custom_name, is_hopper) = {
        let Some(e) = server.entity_of(entity_id) else { return false };
        match &e.data {
            beichen_player::entity::store::EntData::Boat(boat) if boat.is_chest() => (
                boat.items.clone(),
                format!("entity.minecraft.{}", boat.type_name().trim_start_matches("minecraft:")),
                e.custom_name.as_deref().cloned(),
                false,
            ),
            beichen_player::entity::store::EntData::Minecart(cart) if cart.kind.is_container() => (
                cart.items.clone(),
                format!("entity.minecraft.{}", cart.type_name().trim_start_matches("minecraft:")),
                e.custom_name.as_deref().cloned(),
                cart.kind.container_size() == 5,
            ),
            _ => return false,
        }
    };
    // `MenuProvider.getDisplayName` is `Entity.getDisplayName` (`Entity`): the custom name
    // or the entity type's name, for the hopper cart too.
    let title = custom_name.unwrap_or_else(|| Text::translatable(&type_key));
    let cid = {
        let Some(p) = server.players_mut().players.get_mut(&player_id) else { return false };
        p.container_counter = p.container_counter % 100 + 1;
        p.container_counter
    };
    let menu_name = if is_hopper { "minecraft:hopper" } else { "minecraft:generic_9x3" };
    let menu_type = mc_data::registry::protocol_id("minecraft:menu", menu_name).unwrap_or(2);
    let mut menu = if is_hopper {
        beichen_menu::menus::entity_hopper_menu(entity_id, cid, items)
    } else {
        beichen_menu::menus::entity_chest_menu(entity_id, cid, 3, items)
    };
    menu.id = cid;
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return false };
    {
        use mc_protocol::packets::play_clientbound_world as wp;
        p.conn.send(
            wp::OpenScreen::ID,
            &wp::OpenScreen {
                container_id: cid,
                menu_type,
                title,
            },
        );
    }
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
    // `MinecartChest.interact` / `AbstractChestBoat.interact` →
    // `this.gameEvent(GameEvent.CONTAINER_OPEN, player)`
    // (`MinecartChest`, `AbstractChestBoat`): the
    // vehicle is both the source and the event position.
    if let Some(e) = server.entity_of(entity_id) {
        let (level, pos) = (e.level, e.pos);
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::CONTAINER_OPEN,
            pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
        );
    }
    true
}

/// `ServerPlayer.openHorseInventory` (`ServerPlayer`) and
/// `ServerPlayer.openNautilusInventory` (`ServerPlayer`): the mount's saddle,
/// armor and storage menu (`AbstractMountInventoryMenu`), announced with
/// `ClientboundMountScreenOpenPacket` (the container id, the mount's column count, the mount's
/// entity id). The caller applies the mount's `openCustomInventoryScreen` gate.
pub fn open_mount_inventory_menu(server: &mut beichen_state::ServerState, player_id: i32, entity_id: i32) {
    // `ServerPlayer.openHorseInventory` / `openNautilusInventory` (`ServerPlayer`,
    // ): `if (containerMenu != inventoryMenu) closeContainer()`. The client gets the close
    // first, then `doCloseContainer` runs the menu's `removed` write-back and drops it. The new menu is
    // built after that, so it reads the mount as the write-back left it.
    if let Some(old) = server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).map(|m| m.id) {
        if let Some(p) = server.players().players.get(&player_id) {
            use beichen_player::conn::ConnExt;
            use mc_protocol::packets::play_clientbound_world as wp;
            p.conn.send(wp::ContainerClose::ID, &wp::ContainerClose { container_id: old });
        }
        crate::inventory::handle_container_close(server, player_id, old);
    }
    let (mount_type, columns, storage, saddle, armor) = {
        let Some(e) = server.entity_of(entity_id) else { return };
        let beichen_player::entity::store::EntData::Mob(m) = &e.data else { return };
        let mount_type = m.type_name();
        let saddle = m.living.equipment[beichen_player::entity::living::SLOT_SADDLE].clone();
        let armor = m.living.equipment[beichen_player::entity::living::SLOT_BODY].clone();
        // `AbstractMountInventoryMenu` always sizes the storage to
        // `columns * 3` (`AbstractMountInventoryMenu`) — pad the
        // live item list to the full slots.
        let columns = beichen_state::entity_util::horse_mount_inventory_columns_of(m);
        let size = (columns as usize) * 3;
        let mut storage = beichen_state::entity_util::horse_mount_inventory_items_of(m)
            .map(|s| s.to_vec())
            .unwrap_or_default();
        storage.resize(size, beichen_menu::empty_stack());
        (mount_type, columns, storage, saddle, armor)
    };
    let cid = {
        let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
        p.container_counter = p.container_counter % 100 + 1;
        p.container_counter
    };
    let mut menu = beichen_menu::menus::mount_inventory_menu(entity_id, mount_type, cid, storage, saddle, armor);
    menu.id = cid;
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, -1, "");
    {
        let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
        use mc_protocol::packets::play_clientbound_world as wp;
        p.conn.send(
            wp::MountScreenOpen::ID,
            &wp::MountScreenOpen { container_id: cid, inventory_columns: columns, entity_id },
        );
        p.open_menu = Some(menu);
    }
    crate::inventory::broadcast_open_menu_full(server, player_id);
}

/// Mount-inventory write-back: menu locals → the
/// horse-family entity's saddle/armor equipment slots
/// and storage items (the `AbstractMountInventoryMenu`
/// quickMove order — saddle, armor, storage).
///
/// `before` holds the menu's two equipment locals as the click found them (before the click
/// engine ran). Vanilla's equipment slots are `Mob.createEquipmentSlotContainer`'s
/// (`HorseInventoryMenu`) and `Slot.set` reaches `setTheItem` (`Mob`),
/// which marks a NON-EMPTY write with `setGuaranteedDrop` + `setPersistenceRequired`. Only a slot
/// the click actually wrote can be that write: an unrelated click (or pre-existing command/spawn
/// gear) must leave the slot's drop chance alone.
pub fn flush_mount_inventory(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    before: Option<(mc_protocol::item::Slot, mc_protocol::item::Slot)>,
) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let Some(menu) = p.open_menu.as_ref() else { return };
    let beichen_menu::MenuKind::MountInventory { entity, .. } = menu.kind else {
        return;
    };
    let saddle = menu.locals.get(0).cloned();
    let armor = menu.locals.get(1).cloned();
    let storage: Vec<mc_protocol::item::Slot> = menu
        .locals
        .iter()
        .skip(2)
        .cloned()
        .collect();
    let Some(e) = server.entity_of_mut(entity) else { return };
    let beichen_player::entity::store::EntData::Mob(m) = &mut e.data else { return };
    let size = (beichen_state::entity_util::horse_mount_inventory_columns_of(m) as usize) * 3;
    // The click write, per slot: the local changed and the new value is non-empty.
    let wrote = |new: &Option<mc_protocol::item::Slot>, old: Option<&mc_protocol::item::Slot>| -> bool {
        match (new, old) {
            (Some(n), Some(o)) => n != o && n.0.as_ref().is_some_and(|s| !s.is_empty()),
            (Some(n), None) => n.0.as_ref().is_some_and(|s| !s.is_empty()),
            _ => false,
        }
    };
    let wrote_saddle = wrote(&saddle, before.as_ref().map(|(s, _)| s));
    let wrote_body = wrote(&armor, before.as_ref().map(|(_, a)| a));
    if let Some(s) = saddle {
        let stack = s.0.unwrap_or_else(beichen_menu::empty_stack);
        if wrote_saddle {
            m.living.drop_chances[beichen_player::entity::living::SLOT_SADDLE] = 2.0;
            m.persistence_required = true;
        }
        m.living.equipment[beichen_player::entity::living::SLOT_SADDLE] = stack;
    }
    if let Some(s) = armor {
        let stack = s.0.unwrap_or_else(beichen_menu::empty_stack);
        if wrote_body {
            m.living.drop_chances[beichen_player::entity::living::SLOT_BODY] = 2.0;
            m.persistence_required = true;
        }
        m.living.equipment[beichen_player::entity::living::SLOT_BODY] = stack;
    }
    if let Some(items) = beichen_state::entity_util::horse_mount_inventory_items_mut_of(m) {
        items.clear();
        items.resize(size, beichen_menu::empty_stack());
        for (i, s) in storage.into_iter().enumerate().take(size) {
            items[i] = s.0.unwrap_or_else(beichen_menu::empty_stack);
        }
    }
}

/// Vehicle-container write-back: menu locals → the entity's `itemStacks`
/// (mirrors the ender-chest/shulker flushes; called on click and close).
pub fn flush_entity_chest(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let Some(menu) = p.open_menu.as_ref() else { return };
    let entity = match menu.kind {
        beichen_menu::MenuKind::EntityChest { entity, .. }
        | beichen_menu::MenuKind::EntityHopper { entity } => entity,
        _ => return,
    };
    let items: Vec<mc_protocol::item::Slot> = menu
        .locals
        .iter()
        .take(menu.locals.len())
        .cloned()
        .collect();
    let Some(e) = server.entity_of_mut(entity) else { return };
    match &mut e.data {
        beichen_player::entity::store::EntData::Boat(boat) if boat.is_chest() => {
            for (i, s) in items.into_iter().enumerate().take(boat.items.len()) {
                boat.items[i] = s.0.unwrap_or_else(beichen_menu::empty_stack);
            }
        }
        beichen_player::entity::store::EntData::Minecart(cart) if cart.kind.is_container() => {
            for (i, s) in items.into_iter().enumerate().take(cart.items.len()) {
                cart.items[i] = s.0.unwrap_or_else(beichen_menu::empty_stack);
            }
        }
        _ => {}
    }
    let _ = entity;
}
