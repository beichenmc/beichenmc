//! `/item replace` and `/item modify` — `ItemCommands` port (26.3).
//!
//! Registered: `item {replace|fill|override} block <pos> <slots> with <item> [count]`,
//! `item {replace|fill|override} block <pos> <slots> from block <pos> <srcSlots> [modifier]`,
//! the same two tails under `item {replace|fill|override} entity <targets> <slots>` (sourced
//! `from entity <src> <srcSlots> [modifier]`), and `item modify block <pos> <slots> <modifier>` /
//! `item modify entity <targets> <slots> <modifier>` (`ItemCommands.register`, ItemCommands).
//! `<slots>` is a `SlotSourceArgument` (inline SNBT or a named slot id, see `item_slots`).
//! A `<modifier>` is an `item_modifier` id
//! from the datapacks (command/item_modifier_library.rs) or the inline SNBT function form of
//! `ResourceOrIdArgument.lootModifier` (registry id 54, `{type:…}`), run as a loot function
//! (`ItemCommands.applyModifier`).
//!
//! Slot names come from `SlotRanges` (SlotRanges, slot ids via
//! `SlotArgument.parse`, SlotArgument: unknown names throw
//! `slot.unknown`, `*` ranges throw `slot.only_single_allowed`). Entity slot
//! ids resolve through `Player.getSlot` (Player) +
//! `LivingEntity.getSlot` (LivingEntity): inventory items,
//! mainhand/offhand, the four armor pieces, the per-player ender chest
//! (`enderchest.N` → `EnderItems`, `PlayerEnderChestContainer`), the cursor
//! (`player.cursor` → `containerMenu.carried`) and the 2x2 craft grid
//! (`player.crafting.N` → `InventoryMenu.craftSlots`).
//! `armor.body`/`saddle`/`horse.*`/`mob.inventory.*` parse for parity but
//! have no backing slot on this port's `Player` (`getSlot` returns null →
//! `commands.item.target.no_changed.known_item`). Non-player targets expose
//! equipment, villager inventories and container vehicle slots as applicable.

use std::cell::Cell;
use std::rc::Rc;

use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_loot::LootFunction;
use mc_protocol::item::{ItemStack, Slot};
use mc_protocol::text::Text;

use crate::item_slots::{apply_function, build, parse_spec, Provider, Selector, SlotSpec, Target};

use crate::player_cmds::send_success;
use crate::world_cmds::{check_loaded, parse_block_pos};
use crate::{ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_state::level::LevelId;
use beichen_menu::{to_slot, MenuKind};
use crate::host::CommandHost;

/// `/item` root node — `Commands.LEVEL_GAMEMASTERS` (ItemCommands).
const OP: u8 = 2;

// ---------------------------------------------------------------------------
// Slot names (`SlotRanges`)
// ---------------------------------------------------------------------------

/// `SlotRanges` starred groups' prefix ranges: `prefix` + `i` for `i in 0..size`, the
/// slots starting at `base` (`addSlotRange`).
const SLOT_RANGES: [(&str, i32, i32); 7] = [
    ("container.", 0, 54),
    ("hotbar.", 0, 9),
    ("inventory.", 9, 27),
    ("enderchest.", 200, 27),
    ("mob.inventory.", 300, 8),
    ("horse.", 500, 15),
    ("player.crafting.", 500, 4),
];

/// `SlotRanges.nameToIds` for `SlotsArgument` (`execute if items`): every name the table
/// holds, starred groups included (`weapon.*` and `armor.*` in table order).
pub(crate) fn slot_ids(name: &str) -> Result<Vec<i32>, String> {
    match name {
        "weapon.*" => return Ok(vec![98, 99]),
        "armor.*" => return Ok(vec![103, 102, 101, 100, 105]),
        _ => {}
    }
    for (prefix, base, size) in SLOT_RANGES {
        if name.strip_prefix(prefix) == Some("*") {
            return Ok((base..base + size).collect());
        }
    }
    slot_id(name).map(|id| vec![id])
}

/// `SlotRanges.nameToIds` + `SlotArgument.parse`: a *single*-slot name → its
/// vanilla slot id. Mirrors the `SLOTS` table order (SlotRanges);
/// `armor.*`/`weapon.*`/`container.*`-style ranges are rejected with
/// `slot.only_single_allowed` like `SlotArgument.parse` does.
pub(crate) fn slot_id(name: &str) -> Result<i32, String> {
    match name {
        "contents" => return Ok(0),
        "weapon" | "weapon.mainhand" => return Ok(98),
        "weapon.offhand" => return Ok(99),
        "armor.head" => return Ok(103),
        "armor.chest" => return Ok(102),
        "armor.legs" => return Ok(101),
        "armor.feet" => return Ok(100),
        "armor.body" => return Ok(105),
        "saddle" => return Ok(106),
        "horse.chest" | "player.cursor" => return Ok(499),
        // Multi-slot names exist in `SlotRanges` but `SlotArgument.parse`
        // rejects them (`ERROR_ONLY_SINGLE_SLOT_ALLOWED`).
        "weapon.*" | "armor.*" => return Err(crate::lang_msg("slot.only_single_allowed", &[name])),
        _ => {}
    }
    // `addSlotRange(prefix, offset, size)` — names are `prefix + i` for
    // `i in 0..size`; anything else (including `prefix*`) is unknown as a
    // single slot (`SlotRanges` has no other spellings, so the integer parse
    // is only reached for the exact canonical form).
    for (prefix, base, size) in SLOT_RANGES {
        let Some(rest) = name.strip_prefix(prefix) else { continue };
        if rest == "*" {
            return Err(crate::lang_msg("slot.only_single_allowed", &[name]));
        }
        if let Ok(i) = rest.parse::<i32>() {
            if i >= 0 && i < size && format!("{prefix}{i}") == name {
                return Ok(base + i);
            }
        }
        return Err(crate::lang_msg("slot.unknown", &[name]));
    }
    Err(crate::lang_msg("slot.unknown", &[name]))
}

// ---------------------------------------------------------------------------
// Entity-side slots (`Entity.getSlot`)
// ---------------------------------------------------------------------------

/// This port's backing for a vanilla player slot id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntitySlot {
    /// `Inventory.items` index 0..36 (hotbar 0-8, main 9-35).
    Items(usize),
    /// Humanoid armor, head→feet index 0..4 (flat slots 5..9).
    Armor(usize),
    /// `Inventory` offhand (items index 40 / flat 45).
    Offhand,
    /// `EnderItems` 0..27 (`enderchest.N` → 200+N).
    Ender(usize),
    /// `containerMenu.carried` (`player.cursor`, 499).
    Cursor,
    /// `InventoryMenu` 2x2 craft grid (`player.crafting.N`, 500+N).
    Crafting(usize),
}

/// `Player.getSlot` / `LivingEntity.getSlot` / `Entity.getSlot` for the ids
/// `SlotRanges` can produce. `None` = `getSlot` returned null, i.e. the slot
/// is inapplicable to a player (`armor.body`, `saddle`, `horse.*`, …).
pub(crate) fn player_slot(p: &beichen_player::Player, id: i32) -> Option<EntitySlot> {
    match id {
        // `Player.getSlot`: `slot < inventory.getNonEquipmentItems().size()`.
        0..=35 => Some(EntitySlot::Items(id as usize)),
        // `LivingEntity.getEquipmentSlot`: 98/99 hands, 100..103 feet..head
        // (`100 + EquipmentSlot.getIndex()`).
        98 => Some(EntitySlot::Items(p.inventory.selected as usize)),
        99 => Some(EntitySlot::Offhand),
        100 => Some(EntitySlot::Armor(3)), // FEET
        101 => Some(EntitySlot::Armor(2)), // LEGS
        102 => Some(EntitySlot::Armor(1)), // CHEST
        103 => Some(EntitySlot::Armor(0)), // HEAD
        // `Player.getSlot`: ender chest spans 200..227.
        200..=226 => Some(EntitySlot::Ender((id - 200) as usize)),
        499 => Some(EntitySlot::Cursor),
        500..=503 => Some(EntitySlot::Crafting((id - 500) as usize)),
        _ => None,
    }
}

/// `SlotAccess.get` for a player slot.
pub fn player_slot_get(server: &dyn CommandHost, pid: i32, slot: EntitySlot) -> Option<ItemStack> {
    let p = server.players().players.get(&pid)?;
    Some(match slot {
        EntitySlot::Items(i) => stack_of(&p.inventory.slots[beichen_menu::Inventory::items_slot(i)]),
        EntitySlot::Armor(i) => stack_of(&p.inventory.slots[5 + i]),
        EntitySlot::Offhand => stack_of(&p.inventory.slots[45]),
        EntitySlot::Ender(i) => stack_of(&p.ender_items[i]),
        // `Player.getSlot(499)` → `containerMenu.getCarried()`.
        EntitySlot::Cursor => match p.open_menu.as_ref() {
            Some(m) => stack_of(&m.carried),
            None => stack_of(&p.inventory.carried),
        },
        EntitySlot::Crafting(i) => stack_of(&p.craft_grid[i]),
    })
}

/// `SlotAccess.set` for a player slot. Returns `false` when the slot's
/// validator rejects the stack, i.e. exactly when vanilla's
/// `SlotAccess.forEquipmentSlot` predicate fails (LivingEntity:
/// hands and HEAD are free, the other armor slots only accept an item whose
/// `equippable` targets them).
pub fn player_slot_set(server: &mut dyn CommandHost, pid: i32, slot: EntitySlot, stack: ItemStack) -> bool {
    match slot {
        EntitySlot::Armor(i) => {
            // `createEquipmentSlotAccess` restrictive arm (i != HEAD index 0).
            if i != 0
                && !stack.is_empty()
                && beichen_menu::equipment_slot_for(&stack)
                    != Some(beichen_menu::EquipTarget::Armor(i))
            {
                return false;
            }
            let Some(p) = server.players_mut().players.get_mut(&pid) else { return false };
            p.inventory.slots[5 + i] = to_slot(stack);
            p.inventory.dirty.insert(5 + i);
            p.equipment_dirty = true;
        }
        EntitySlot::Items(i) => {
            let flat = beichen_menu::Inventory::items_slot(i);
            let Some(p) = server.players_mut().players.get_mut(&pid) else { return false };
            p.inventory.slots[flat] = to_slot(stack);
            p.inventory.dirty.insert(flat);
            // Mainhand (`select`ed hotbar slot) is an equipment slot too.
            if i < 9 && i == p.inventory.selected as usize {
                p.equipment_dirty = true;
            }
        }
        EntitySlot::Offhand => {
            let Some(p) = server.players_mut().players.get_mut(&pid) else { return false };
            p.inventory.slots[45] = to_slot(stack);
            p.inventory.dirty.insert(45);
            p.equipment_dirty = true;
        }
        EntitySlot::Ender(i) => {
            // `PlayerEnderChestContainer.setItem` — the live container slot.
            // The open ender-chest menu holds a snapshot of `EnderItems`
            // (`open_ender_chest_menu`) that is written back on close
            // (`flush_ender_chest`), so the write must land in both or the
            // close would resurrect the old stack.
            let Some(p) = server.players_mut().players.get_mut(&pid) else { return false };
            p.ender_items[i] = to_slot(stack.clone());
            if let Some(menu) = p.open_menu.as_mut() {
                if matches!(menu.kind, MenuKind::EnderChest { .. }) && i < menu.locals.len() {
                    menu.locals[i] = to_slot(stack);
                }
            }
        }
        EntitySlot::Cursor => {
            let Some(p) = server.players_mut().players.get_mut(&pid) else { return false };
            // The client has a single cursor: the open menu owns it when one
            // is open, `inventory.carried` mirrors it otherwise
            // (`handle_container_close`, `handle_container_click`).
            p.inventory.carried = to_slot(stack.clone());
            if let Some(menu) = p.open_menu.as_mut() {
                menu.carried = to_slot(stack);
            }
        }
        EntitySlot::Crafting(i) => {
            let Some(p) = server.players_mut().players.get_mut(&pid) else { return false };
            p.craft_grid[i] = to_slot(stack);
        }
    }
    true
}

fn stack_of(slot: &Slot) -> ItemStack {
    beichen_menu::slot_item(slot)
}

/// `Entity.getSlot(slot)` read for `execute if items entity`: a player's slot through
/// [`player_slot`], a mob's equipment through its `EquipmentSlot` index. `None` when the slot
/// does not apply to the target (`getSlot` returned null).
pub(crate) fn slot_stack_of(server: &dyn CommandHost, eid: i32, slot: i32) -> Option<ItemStack> {
    use beichen_player::entity::living::{SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND, SLOT_SADDLE};
    use beichen_player::entity::store::EntData;
    if let Some(p) = server.players().players.get(&eid) {
        let eslot = player_slot(p, slot)?;
        return player_slot_get(server, eid, eslot);
    }
    if (0..54).contains(&slot) {
        return vehicle_items(server, eid)?.get(slot as usize).cloned();
    }
    // `AbstractVillager.getSlot` (`AbstractVillager`): slots
    // 300-307 are the villager/wandering-trader `SimpleContainer(8)`
    // inventory. `SimpleContainer.getSlot` never returns null for an in-range
    // slot — an empty slot reads `ItemStack.EMPTY`, so the slot exists even
    // when it holds nothing (`mob.inventory.N` names ids 300+N,
    // `SlotRanges`).
    if (300..308).contains(&slot) {
        let variant = match server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::Mob(mob)) => &mob.variant,
            _ => return None,
        };
        return match variant {
            beichen_player::entity::living::MobVariant::Villager { inventory, .. }
            | beichen_player::entity::living::MobVariant::WanderingTrader { inventory, .. } => {
                Some(inventory.items[(slot - 300) as usize].clone())
            }
            _ => None,
        };
    }
    let index = match slot {
        98 => SLOT_MAINHAND,
        99 => SLOT_OFFHAND,
        100 => SLOT_FEET,
        101 => SLOT_LEGS,
        102 => SLOT_CHEST,
        103 => SLOT_HEAD,
        105 => SLOT_BODY,
        106 => SLOT_SADDLE,
        _ => return None,
    };
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => Some(mob.living.equipment[index].clone()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Block-side containers (`Container` block entities)
// ---------------------------------------------------------------------------

/// The `Container` block entities this port persists, with their slot counts
/// (`ChestBlockEntity.getContainerSize` 27 / `BarrelBlockEntity` 27 /
/// `ShulkerBoxBlockEntity` 27 / `AbstractFurnaceBlockEntity` 3 /
/// `BrewingStandBlockEntity` 5 / `ShelfBlockEntity` 3 /
/// `ChiseledBookShelfBlockEntity` 6 / `ContainerSingleItem` 1).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockContainer {
    /// chest / trapped_chest / every copper chest — one 27-slot half per block
    /// (`CompoundContainer` merging is menu-side only, `ItemCommands.getContainer` sees one half).
    Chest,
    Barrel,
    Shulker,
    Furnace,
    Brewing,
    /// A plain `Items` block entity: dispenser, dropper, crafter (9) and hopper (5), the
    /// `ItemCommands.getContainer` `Container` check (`ItemCommands`).
    Items(usize),
    /// `ShelfBlockEntity` over `ListBackedContainer` (`ShelfBlockEntity`, `MAX_ITEMS = 3`).
    Shelf,
    /// `ChiseledBookShelfBlockEntity` over `ListBackedContainer`
    /// (`ChiseledBookShelfBlockEntity`, `MAX_BOOKS_IN_STORAGE = 6`).
    Bookshelf,
    /// `DecoratedPotBlockEntity`, a `ContainerSingleItem.BlockContainerSingleItem`
    /// (`DecoratedPotBlockEntity`): one slot.
    Pot,
    /// `JukeboxBlockEntity`, a `ContainerSingleItem.BlockContainerSingleItem`
    /// (`JukeboxBlockEntity`): one record slot.
    Jukebox,
}

impl BlockContainer {
    pub(crate) fn size(self) -> usize {
        match self {
            BlockContainer::Chest | BlockContainer::Barrel | BlockContainer::Shulker => 27,
            BlockContainer::Furnace => 3,
            BlockContainer::Brewing => 5,
            BlockContainer::Shelf => beichen_world::shelf::MAX_ITEMS,
            BlockContainer::Bookshelf => beichen_world::chiseled_bookshelf::MAX_BOOKS_IN_STORAGE,
            BlockContainer::Pot | BlockContainer::Jukebox => 1,
            BlockContainer::Items(n) => n,
        }
    }
}

/// `BlockItemAccessor.getContainer` (BlockItemAccessor): `Level.getBlockEntity(pos) instanceof Container`,
/// by block here, since this port keeps chest/barrel contents in the BE compound and the rest in typed BE lists.
/// Every 26.3 block entity class that implements `Container` is covered:
/// - `ChestBlockEntity` (`ChestBlock.newBlockEntity`, `ChestBlock`): chest, trapped chest and every
///   copper chest, which is a `ChestBlock` passing `BlockEntityTypes.CHEST` (`CopperChestBlock`);
/// - `BarrelBlockEntity`, `ShulkerBoxBlockEntity`, `AbstractFurnaceBlockEntity`, `BrewingStandBlockEntity`,
///   `DispenserBlockEntity`/`DropperBlockEntity`, `HopperBlockEntity`, `CrafterBlockEntity` — all
///   `RandomizableContainerBlockEntity`/`BaseContainerBlockEntity` subclasses
///   (`BaseContainerBlockEntity implements Container`);
/// - `ShelfBlockEntity` and `ChiseledBookShelfBlockEntity` (`ListBackedContainer extends Container`);
/// - `DecoratedPotBlockEntity` and `JukeboxBlockEntity` (`ContainerSingleItem extends Container`).
///
/// Non-container blocks (the ender chest, a sign's BE, a campfire's `Clearable`-only BE) are `None`, which the
/// callers report as `commands.item.*.not_a_container` (`getBlockSlots`' `exceptionType`, BlockItemAccessor).
pub(crate) fn block_container(server: &dyn CommandHost, level: LevelId, pos: BlockPos) -> Option<BlockContainer> {
    let block = server.level(level).world.block_state(pos).block();
    let name = block.name();
    Some(match name {
        "minecraft:chest" | "minecraft:trapped_chest" => BlockContainer::Chest,
        "minecraft:barrel" => BlockContainer::Barrel,
        "minecraft:brewing_stand" => BlockContainer::Brewing,
        "minecraft:dispenser" | "minecraft:dropper" => BlockContainer::Items(9),
        "minecraft:hopper" => BlockContainer::Items(5),
        "minecraft:crafter" => BlockContainer::Items(9),
        _ => {
            if beichen_world::blocks::misc::is_chest_family(name) {
                // The copper chests: `ChestBlock` subclasses whose BE is a `ChestBlockEntity`.
                BlockContainer::Chest
            } else if beichen_world::shulker::is_shulker_box(name) {
                BlockContainer::Shulker
            } else if matches!(name, "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker") {
                BlockContainer::Furnace
            } else {
                // The remaining `Container` block entities are keyed by their block-entity type
                // (`Block.getItemBlockEntityType` → the class that implements the interface).
                match block.block_entity_type() {
                    Some("minecraft:shelf") => BlockContainer::Shelf,
                    Some("minecraft:chiseled_bookshelf") => BlockContainer::Bookshelf,
                    Some("minecraft:decorated_pot") => BlockContainer::Pot,
                    Some("minecraft:jukebox") => BlockContainer::Jukebox,
                    _ => return None,
                }
            }
        }
    })
}

/// Slot check + `Container.getItem(slot)`. `source` picks the
/// `commands.item.source.*` message pair (`getBlockItem` →
/// `getContainer(…, ERROR_SOURCE_NOT_A_CONTAINER)` + `getItemInSlot`,
/// ItemCommands).
pub(crate) fn read_block_slot(
    server: &dyn CommandHost,
    level: LevelId,
    pos: BlockPos,
    slot: i32,
    source: bool,
) -> Result<ItemStack, String> {
    let Some(kind) = block_container(server, level, pos) else {
        return Err(not_a_container(pos, source));
    };
    if slot < 0 || slot as usize >= kind.size() {
        return Err(no_such_slot(slot, source));
    }
    read_container_slot(server, level, pos, kind, slot as usize)
}

/// `Container.getItem(slot)` for one of the storage shapes.
pub(crate) fn read_container_slot(
    server: &dyn CommandHost,
    level: LevelId,
    pos: BlockPos,
    kind: BlockContainer,
    slot: usize,
) -> Result<ItemStack, String> {
    let world = &server.level(level).world;
    Ok(match kind {
        BlockContainer::Chest | BlockContainer::Barrel | BlockContainer::Items(_) => world
            .block_entity(pos)
            .map(|be| beichen_world::items_nbt::items_from_be(be, kind.size())[slot].clone())
            .unwrap_or_else(beichen_menu::empty_stack),
        BlockContainer::Shulker => world
            .shulker_box(pos)
            .map(|sb| sb.items[slot].clone())
            .unwrap_or_else(beichen_menu::empty_stack),
        BlockContainer::Furnace => world
            .furnace(pos)
            .map(|f| f.items[slot].clone())
            .unwrap_or_else(beichen_menu::empty_stack),
        BlockContainer::Brewing => world
            .brewing_stand(pos)
            .map(|b| b.items[slot].clone())
            .unwrap_or_else(beichen_menu::empty_stack),
        // `ShelfBlockEntity` over a `ListBackedContainer`: the live BE, else its stored compound.
        BlockContainer::Shelf => {
            use beichen_world::list_container::ListBackedContainer as _;
            world.shelf_entity(pos).map_or_else(
                || {
                    world.block_entity(pos).map_or_else(beichen_menu::empty_stack, |be| {
                        beichen_world::items_nbt::items_from_be(be, kind.size())[slot].clone()
                    })
                },
                |shelf| shelf.get_item(slot).clone(),
            )
        }
        // `ChiseledBookShelfBlockEntity.getItem` (`ListBackedContainer`).
        BlockContainer::Bookshelf => world.chiseled_bookshelf(pos).map_or_else(
            || {
                world.block_entity(pos).map_or_else(beichen_menu::empty_stack, |be| {
                    beichen_world::items_nbt::items_from_be(be, kind.size())[slot].clone()
                })
            },
            |books| books.slot_items()[slot].clone(),
        ),
        // `DecoratedPotBlockEntity.getTheItem` / `JukeboxBlockEntity.getTheItem`.
        BlockContainer::Pot => world
            .decorated_pot(pos)
            .map(|pot| pot.item())
            .or_else(|| {
                world
                    .block_entity(pos)
                    .map(|be| beichen_world::decorated_pot::DecoratedPot::from_nbt(be).item())
            })
            .unwrap_or_else(beichen_menu::empty_stack),
        BlockContainer::Jukebox => world
            .jukebox(pos)
            .map(|j| j.item.clone())
            .or_else(|| {
                world
                    .block_entity(pos)
                    .map(|be| beichen_world::jukebox::Jukebox::from_nbt(be).item)
            })
            .unwrap_or_else(beichen_menu::empty_stack),
    })
}

/// `Container.setItem(slot, stack)` for each storage shape
/// (`setBlockItem`, ItemCommands) + write-through to every open
/// menu viewing the container (`AbstractContainerMenu.broadcastChanges`). `notify` is the
/// `BlockEntity.setChanged` the write ends with; `/loot insert block` passes `false` for the slots of
/// one drop and notifies once (`notify_container`), as `blockDistribute` does
/// (`LootCommand`).
pub(crate) fn write_block_slot(
    server: &mut dyn CommandHost,
    level: LevelId,
    pos: BlockPos,
    slot: i32,
    stack: &ItemStack,
    notify: bool,
) -> Result<(), String> {
    let Some(kind) = block_container(server, level, pos) else {
        return Err(not_a_container(pos, false));
    };
    if slot < 0 || slot as usize >= kind.size() {
        return Err(no_such_slot(slot, false));
    }
    // `RandomizableContainerBlockEntity.setItem` (`RandomizableContainerBlockEntity`) and
    // `DecoratedPotBlockEntity.setTheItem` roll a pending loot table into the block entity
    // before the write, so the loot never lands over the stack that was just put in.
    roll_container_loot(server, level, pos, kind);
    let i = slot as usize;
    match kind {
        BlockContainer::Chest | BlockContainer::Barrel | BlockContainer::Items(_) => {
            // `BaseContainerBlockEntity.saveAdditional` — `Items` +
            // id/x/y/z on the BE compound (chests/barrels have no dedicated
            // ticking struct; the compound IS the BE).
            let name = server.level(level).world.block_state(pos).block();
            let mut be = server
                .level(level)
                .world
                .block_entity(pos)
                .cloned()
                .unwrap_or_else(mc_nbt::Compound::new);
            let mut items = beichen_world::items_nbt::items_from_be(&be, kind.size());
            items[i] = stack.clone();
            if be.get_str("id").is_none() {
                let id = name
                    .block_entity_type()
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| name.name().to_string());
                be.insert("id", mc_nbt::Tag::String(id));
            }
            be.insert("x", mc_nbt::Tag::Int(pos.x));
            be.insert("y", mc_nbt::Tag::Int(pos.y));
            be.insert("z", mc_nbt::Tag::Int(pos.z));
            be.insert("Items", mc_nbt::Tag::List(beichen_world::items_nbt::items_to_be(&items)));
            // `CrafterBlockEntity.setItem` (`CrafterBlockEntity`): writing a disabled slot enables it.
            let mut disabled = beichen_world::items_nbt::crafter_disabled_slots(&be);
            if name.name() == "minecraft:crafter" && disabled[i] {
                disabled[i] = false;
                beichen_world::items_nbt::set_crafter_disabled_slots(&mut be, &disabled);
            }
            server.level_mut(level).world.set_block_entity(pos, be);
        }
        BlockContainer::Shulker => {
            let world = &mut server.level_mut(level).world;
            world.ensure_shulker_box(pos);
            if let Some(sb) = world.shulker_box_mut(pos) {
                sb.items[i] = stack.clone();
            }
            if let Some(sb) = world.shulker_box(pos).cloned() {
                beichen_world::shulker::persist(world, pos, &sb);
            }
        }
        BlockContainer::Furnace => {
            server.set_furnace_slot(level, pos, i, stack);
        }
        BlockContainer::Brewing => {
            let world = &mut server.level_mut(level).world;
            world.ensure_brewing_stand(pos);
            if let Some(b) = world.brewing_stand_mut(pos) {
                b.items[i] = stack.clone();
            }
            if let Some(b) = world.brewing_stand(pos).cloned() {
                beichen_world::brewing::persist(world, pos, &b);
            }
        }
        // `ShelfBlockEntity.setItem` is `ListBackedContainer.setItem` (`ListBackedContainer` →
        // `setItemNoUpdate`, which `limitSize`s the stack), and `ShelfBlockEntity.setChanged`
        //  persists the compound, sends the block update and posts `BLOCK_ACTIVATE` — once for the
        // whole `blockDistribute` drop, not per grown slot.
        BlockContainer::Shelf => {
            {
                let world = &mut server.level_mut(level).world;
                world.ensure_shelf(pos);
                if let Some(shelf) = world.shelf_entity_mut(pos) {
                    use beichen_world::list_container::ListBackedContainer as _;
                    shelf.set_item(i, stack.clone());
                }
            }
            if notify {
                server.shelf_set_changed(level, pos, Some(beichen_world::game_event::GameEvent::BLOCK_ACTIVATE));
            }
        }
        // `ChiseledBookShelfBlockEntity.setItem`: an accepted book (`#minecraft:bookshelf_books`) or
        // an empty stack goes in and `updateState` rewrites the `slot_N_occupied` flags; any other stack is
        // refused and nothing is written.
        BlockContainer::Bookshelf => {
            server.set_bookshelf_slot(level, pos, i, stack);
        }
        // `DecoratedPotBlockEntity.setTheItem` (`DecoratedPotBlockEntity`): `unpackLootTable(null)`
        // first, then the held stack. `ContainerSingleItem.setItem` is a bare `setTheItem`
        // (`ContainerSingleItem`), so no state write follows.
        BlockContainer::Pot => {
            // `unpackLootTable(null)` first, then the held stack (`DecoratedPotBlockEntity`).
            roll_container_loot(server, level, pos, kind);
            let world = &mut server.level_mut(level).world;
            if let Some(pot) = world.decorated_pot_mut(pos) {
                pot.set_item(stack.clone());
            }
            // `decoratedPot.setChanged()` (`DecoratedPotBlock`): the chunk compound is this port's
            // save record (`DecoratedPotBlockEntity`), so the write lands in it now instead of
            // surviving only in the live list until an unrelated save.
            world.persist_decorated_pot(pos);
        }
        // `JukeboxBlockEntity.setTheItem` through the host: the `HAS_RECORD` state write, the song
        // events and the neighbour pulse.
        BlockContainer::Jukebox => {
            server.set_jukebox_item(level, pos, stack.clone());
        }
    }
    // `/item replace` → `Container.setItem` → `setChanged` (`BlockEntity`).
    // `HopperBlockEntity.setItem` (`HopperBlockEntity`) overrides the base
    // `BaseContainerBlockEntity.setItem` and never calls `setChanged`, so a direct write
    // into a hopper must not pulse its comparators; a hopper's own transfer pulses through
    // `tryMoveItems`' explicit `setChanged` instead.
    if notify && server.level(level).world.block_state(pos).block().name() != "minecraft:hopper" {
        server.block_entity_changed(level, pos);
    }
    sync_container_viewers(server, level, pos, slot as usize, stack);
    Ok(())
}

/// `container.setChanged()` once for a whole `blockDistribute` drop (`LootCommand`): vanilla
/// grows the merged stacks in place and notifies after them, so a drop that fills two slots still pulses
/// the comparator and posts `BLOCK_ACTIVATE` once.
pub(crate) fn notify_container(server: &mut dyn CommandHost, level: LevelId, pos: BlockPos, kind: BlockContainer) {
    match kind {
        // `ShelfBlockEntity.setChanged`: persist, `BLOCK_ACTIVATE`, block update and BE broadcast.
        BlockContainer::Shelf => {
            server.shelf_set_changed(level, pos, Some(beichen_world::game_event::GameEvent::BLOCK_ACTIVATE))
        }
        _ => server.block_entity_changed(level, pos),
    }
}

/// The open menus that render this container hold snapshots of its contents
/// (`chest_menu`/`shulker_menu`/`furnace_menu`/`brewing_menu` locals), so a
/// write must land in the menu too — otherwise the viewer's next click flush
/// (`flush_chest`, `flush_brewing`, …) writes the stale stack back, and the
/// diff-sync would never show the change. Vanilla mounts menus on the live
/// `Container` and `broadcastChanges` covers this.
fn sync_container_viewers(server: &mut dyn CommandHost, level: LevelId, pos: BlockPos, slot: usize, stack: &ItemStack) {
    let ids: Vec<i32> = server
        .players().players
        .iter()
        .filter(|(_, p)| {
            p.level == level
                && p.open_menu
                    .as_ref()
                    .is_some_and(|m| menu_local_for(m, pos, slot).is_some())
        })
        .map(|(id, _)| *id)
        .collect();
    for pid in ids {
        let Some(p) = server.players_mut().players.get_mut(&pid) else { continue };
        let Some(menu) = p.open_menu.as_mut() else { continue };
        let Some(local) = menu_local_for(menu, pos, slot) else { continue };
        menu.locals[local] = to_slot(stack.clone());
        // The locals and the `backing_items` snapshot must move together: a snapshot left at the old
        // content lets a later writer that restores that content skip the refresh, and the stale local
        // then flushes over the block entity (the ABA of `Slot`'s live container).
        server.refresh_open_menu(pid);
        server.broadcast_open_menu(pid);
    }
}

/// Menu-local index of a block container slot, when this menu renders `pos`.
fn menu_local_for(menu: &beichen_menu::Menu, pos: BlockPos, slot: usize) -> Option<usize> {
    let base = match menu.kind {
        // `CompoundContainer`: the left half owns 0..27, the right 27..54.
        MenuKind::Chest { pos: p1, pos2, .. } => {
            if p1 == pos {
                0
            } else if pos2 == Some(pos) {
                27
            } else {
                return None;
            }
        }
        MenuKind::Shulker { pos: p } | MenuKind::Furnace { pos: p, .. } | MenuKind::Brewing { pos: p } => {
            if p != pos {
                return None;
            }
            0
        }
        // `HopperMenu`, `DispenserMenu` and `CrafterMenu` expose the block's
        // `Items` from slot 0. The crafter's result local (9) is not a container
        // slot, so it is excluded.
        MenuKind::Hopper { pos: p } | MenuKind::Dispenser { pos: p } | MenuKind::Crafter { pos: p } => {
            if p != pos || (matches!(menu.kind, MenuKind::Crafter { .. }) && slot >= 9) {
                return None;
            }
            0
        }
        _ => return None,
    };
    let local = base + slot;
    (local < menu.locals.len()).then_some(local)
}

pub(crate) fn not_a_container(pos: BlockPos, source: bool) -> String {
    let key = if source {
        "commands.item.source.not_a_container"
    } else {
        "commands.item.target.not_a_container"
    };
    crate::lang_msg(key, &[&pos.x.to_string(), &pos.y.to_string(), &pos.z.to_string()])
}

pub(crate) fn no_such_slot(slot: i32, source: bool) -> String {
    let key = if source {
        "commands.item.source.no_such_slot"
    } else {
        "commands.item.target.no_such_slot"
    };
    crate::lang_msg(key, &[&slot.to_string()])
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

/// `ItemCommands.register` (ItemCommands): the `replace|fill|override` branches (each with a `block` and an
/// `entity` target) and the `modify` branch, all under `/item`, which requires `Commands.LEVEL_GAMEMASTERS`.
pub fn register(d: &mut Dispatcher) {
    let item = d.literal("item");
    d.require(item, OP);

    // item {replace|fill|override} {block <pos>|entity <targets>} <slots> {with … | from …}
    // (ItemCommands).
    for (name, mode) in [("replace", Mode::Replace), ("fill", Mode::Fill), ("override", Mode::Override)] {
        let branch = d.child(item, NodeKind::Literal(name.into()), OP);
        let block = d.child(branch, NodeKind::Literal("block".into()), OP);
        let b_pos = d.child(block, arg("target", ArgumentKind::BlockPos), OP);
        let b_slots = d.child(b_pos, arg("slots", ArgumentKind::SlotSource), OP);
        register_write_tail(d, b_slots, mode, Dest::Block);
        let entity = d.child(branch, NodeKind::Literal("entity".into()), OP);
        let e_targets = d.child(entity, arg("target", ArgumentKind::Entity { single: false, players_only: false }), OP);
        let e_slots = d.child(e_targets, arg("slots", ArgumentKind::SlotSource), OP);
        register_write_tail(d, e_slots, mode, Dest::Entity);
    }

    // item modify {block <pos>|entity <targets>} <slots> <modifier> (ItemCommands).
    let modify = d.child(item, NodeKind::Literal("modify".into()), OP);
    let m_block = d.child(modify, NodeKind::Literal("block".into()), OP);
    let m_pos = d.child(m_block, arg("target", ArgumentKind::BlockPos), OP);
    let m_slots = d.child(m_pos, arg("slots", ArgumentKind::SlotSource), OP);
    let m_mod = d.child(m_slots, modifier_arg(), OP);
    d.on(m_mod, OP, |ctx| modify_command(ctx, Dest::Block));
    let m_entity = d.child(modify, NodeKind::Literal("entity".into()), OP);
    let m_targets = d.child(m_entity, arg("target", ArgumentKind::Entity { single: false, players_only: false }), OP);
    let m_eslots = d.child(m_targets, arg("slots", ArgumentKind::SlotSource), OP);
    let m_emod = d.child(m_eslots, modifier_arg(), OP);
    d.on(m_emod, OP, |ctx| modify_command(ctx, Dest::Entity));
}

/// The `with` and `from` tails of a write branch hanging off its `slots` node (`ItemCommands.wrapSetItems`,
/// ItemCommands). Capture indices: `with <item>` at slots+1, `[count]` at slots+2; `from block <pos>
/// <srcSlots> [modifier]` at slots+1..+4, +4, +5; `from entity <src> <srcSlots> [modifier]` at slots+1, +2, +3.
fn register_write_tail(d: &mut Dispatcher, slots: usize, mode: Mode, dest: Dest) {
    let with = d.child(slots, NodeKind::Literal("with".into()), OP);
    let w_item = d.child(with, arg("item", ArgumentKind::Item), OP);
    d.on(w_item, OP, move |ctx| write_with(ctx, mode, dest, false));
    let w_count = d.child(w_item, arg("count", count_arg_kind()), OP);
    d.on(w_count, OP, move |ctx| write_with(ctx, mode, dest, true));

    let from = d.child(slots, NodeKind::Literal("from".into()), OP);
    let f_block = d.child(from, NodeKind::Literal("block".into()), OP);
    let fb_pos = d.child(f_block, arg("source", ArgumentKind::BlockPos), OP);
    let fb_slots = d.child(fb_pos, arg("sourceSlots", ArgumentKind::SlotSource), OP);
    d.on(fb_slots, OP, move |ctx| write_from(ctx, mode, dest, FromSource::Block, false));
    let fb_mod = d.child(fb_slots, modifier_arg(), OP);
    d.on(fb_mod, OP, move |ctx| write_from(ctx, mode, dest, FromSource::Block, true));

    let f_entity = d.child(from, NodeKind::Literal("entity".into()), OP);
    let fe_source = d.child(f_entity, arg("source", ArgumentKind::Entity { single: false, players_only: false }), OP);
    let fe_slots = d.child(fe_source, arg("sourceSlots", ArgumentKind::SlotSource), OP);
    d.on(fe_slots, OP, move |ctx| write_from(ctx, mode, dest, FromSource::Entity, false));
    let fe_mod = d.child(fe_slots, modifier_arg(), OP);
    d.on(fe_mod, OP, move |ctx| write_from(ctx, mode, dest, FromSource::Entity, true));
}

/// `ItemCommands.replaceItemProvider` / `fillItemProvider` / `overrideItemProvider` (ItemCommands):
/// `replace` takes each item once, `fill` cycles them, and `override` takes them once and then empties the rest.
#[derive(Clone, Copy)]
enum Mode {
    Replace,
    Fill,
    Override,
}

/// The target named before `slots`: a block container position, or the entity selector.
#[derive(Clone, Copy)]
enum Dest {
    Block,
    Entity,
}

/// The `from` source kind (`BlockItemAccessor` or `EntityItemAccessor` as the source provider).
#[derive(Clone, Copy)]
enum FromSource {
    Block,
    Entity,
}

/// Which accessor message a write reports: `getReplaceSuccess` or `getModifySuccess`.
#[derive(Clone, Copy)]
enum Verb {
    Replace,
    Modify,
}

impl Dest {
    /// Capture index of the `slots` argument. A block target takes three coordinate tokens.
    fn slots_idx(self) -> usize {
        match self {
            Dest::Block => 3,
            Dest::Entity => 1,
        }
    }

    /// The targets before `slots`: `BlockPosArgument.getLoadedBlockPos` (BlockItemAccessor)
    /// or every selected entity (`EntityArgument.getEntities`).
    fn targets(self, ctx: &CommandCtx) -> Result<Vec<Target>, String> {
        match self {
            Dest::Block => {
                let pos = parse_block_pos(ctx, &ctx.parsed.args[0..3])?;
                check_loaded(ctx, pos)?;
                Ok(vec![Target::Block(ctx.source_level(), pos)])
            }
            Dest::Entity => Ok(entity_targets(ctx, 0)?.into_iter().map(Target::Entity).collect()),
        }
    }
}

fn provider(mode: Mode, items: Vec<ItemStack>) -> Provider {
    match mode {
        Mode::Replace => Provider::of(items),
        Mode::Fill => Provider::cycle(items),
        Mode::Override => Provider::of(items).or_empty(),
    }
}

/// `ItemCommands.wrapSetItems` `with <item> [count]`: one stack of `count` (ItemCommands), written
/// through `ItemCommands.setItem` (ItemCommands), which hands the stack on as the known item.
fn write_with(ctx: &mut CommandCtx, mode: Mode, dest: Dest, has_count: bool) -> Result<(), String> {
    let slots = dest.slots_idx();
    let targets = dest.targets(ctx)?;
    let spec = parse_spec(&ctx.parsed.args[slots])?;
    let count = if has_count { count_arg(ctx, slots + 2)? } else { 1 };
    let stack = item_arg(ctx, slots + 1, count)?;
    let items = provider(mode, vec![stack.clone()]);
    replace_items(ctx, &targets, &spec, items, Some(&stack))
}

/// `ItemCommands.wrapSetItems` `from block|entity <source> <sourceSlots> [modifier]` (ItemCommands): the
/// source items come from `ItemCommands.getItems` (ItemCommands) through the modifier, then are written to the target.
fn write_from(ctx: &mut CommandCtx, mode: Mode, dest: Dest, source: FromSource, has_modifier: bool) -> Result<(), String> {
    let slots = dest.slots_idx();
    let targets = dest.targets(ctx)?;
    let spec = parse_spec(&ctx.parsed.args[slots])?;
    let (src_slots, modifier) = match source {
        FromSource::Block => (slots + 4, slots + 5),
        FromSource::Entity => (slots + 2, slots + 3),
    };
    // `EntityItemAccessor.getSlots` (EntityItemAccessor): every matched source entity's slots,
    // concatenated in order; a block source is the one container.
    let sources: Vec<Target> = match source {
        FromSource::Block => {
            let pos = parse_block_pos(ctx, &ctx.parsed.args[slots + 1..slots + 4])?;
            check_loaded(ctx, pos)?;
            vec![Target::Block(ctx.source_level(), pos)]
        }
        FromSource::Entity => entity_targets(ctx, slots + 1)?.into_iter().map(Target::Entity).collect(),
    };
    let src_spec = parse_spec(&ctx.parsed.args[src_slots])?;
    // `ItemCommands.getItems` resolves the `modifier` argument before `ItemAccessor.getSlots` reads the
    // source (`ResourceOrIdArgument.getLootModifier`, ItemCommands), so an unknown modifier
    // fails the command with the source untouched — a pending source table stays pending.
    let modifier_fn = if has_modifier {
        let raw = ctx.parsed.args[modifier].clone();
        Some(resolve_modifier(ctx, &raw)?)
    } else {
        None
    };
    let mut copies = Vec::new();
    for source_target in sources {
        // `read_items` rolls a pending container before it reads (`ItemAccessor.getSlots` +
        // `SlotCollection.itemCopies`).
        copies.extend(build(ctx, &src_spec, source_target, true)?.read_items(ctx));
    }
    if copies.is_empty() {
        return Err(no_such_source(&src_spec));
    }
    let items = match modifier_fn {
        Some(func) => {
            let c: &CommandCtx = ctx;
            copies.into_iter().map(|s| apply_function(c, &func, s)).collect::<Result<Vec<_>, _>>()?
        }
        None => copies,
    };
    replace_items(ctx, &targets, &spec, provider(mode, items), None)
}

/// `ItemCommands.setItems` (ItemCommands): every target takes the provider's items
/// in order, restarting for each target, with one selection counter shared across targets.
fn replace_items(
    ctx: &mut CommandCtx,
    targets: &[Target],
    spec: &SlotSpec,
    mut items: Provider,
    known: Option<&ItemStack>,
) -> Result<(), String> {
    let counter = Rc::new(Cell::new(0));
    let sel = Selector::tracking(counter.clone());
    let mut changed = Vec::with_capacity(targets.len());
    for &target in targets {
        let col = build(ctx, spec, target, false)?;
        items.restart();
        changed.push((target, col.replace(ctx, &mut items, &sel)));
    }
    if counter.get() == 0 {
        return Err(no_such_target(spec));
    }
    change_feedback(ctx, &changed, known, Verb::Replace)
}

/// `ItemCommands.modifyItems` (ItemCommands): the non-empty selected slots through the
/// modifier, with `NON_EMPTY_SLOTS` selection.
fn modify_items(ctx: &mut CommandCtx, targets: &[Target], spec: &SlotSpec, func: &LootFunction) -> Result<(), String> {
    let counter = Rc::new(Cell::new(0));
    let sel = Selector::tracking_non_empty(counter.clone());
    let mut changed = Vec::with_capacity(targets.len());
    for &target in targets {
        let col = build(ctx, spec, target, false)?;
        changed.push((target, col.modify(ctx, func, &sel)?));
    }
    if counter.get() == 0 {
        return Err(no_such_target(spec));
    }
    change_feedback(ctx, &changed, None, Verb::Modify)
}

/// The `modify` branch of `ItemCommands.register` (ItemCommands): `modifier` is the capture after `slots`.
fn modify_command(ctx: &mut CommandCtx, dest: Dest) -> Result<(), String> {
    let slots = dest.slots_idx();
    let targets = dest.targets(ctx)?;
    let spec = parse_spec(&ctx.parsed.args[slots])?;
    let raw = ctx.parsed.args[slots + 1].clone();
    let func = resolve_modifier(ctx, &raw)?;
    modify_items(ctx, &targets, &spec, &func)
}

/// `BlockItemAccessor.getReplaceSuccess` / `getModifySuccess` (BlockItemAccessor; `RESPONSE_SET*`,
/// `RESPONSE_MODIFY`) and `EntityItemAccessor` (EntityItemAccessor; `RESPONSE_*`): the
/// `CommandResponseTracker.sendFeedback` over the per-target counts (`NON_ZERO` elements). The slot count is the total
/// changed across targets, which is the command's result.
fn change_feedback(
    ctx: &mut CommandCtx,
    changed: &[(Target, usize)],
    known: Option<&ItemStack>,
    verb: Verb,
) -> Result<(), String> {
    let total: usize = changed.iter().map(|(_, n)| n).sum();
    ctx.result = Some((true, total as i32));
    let hit: Vec<Target> = changed.iter().filter(|(_, n)| *n > 0).map(|(t, _)| *t).collect();
    if hit.is_empty() {
        // `ERROR_TARGET_NO_CHANGES[_KNOWN_ITEM]` (ItemCommands).
        return Err(match (verb, known) {
            (Verb::Replace, Some(item)) => crate::lang_msg(
                "commands.item.target.failed.known_item",
                // `translatableEscape` stringifies the `ItemStack` argument: `ItemStack.toString` is
                // `"<count> <id>"` (`commands.item.target.failed.known_item` prints it verbatim).
                &[&format!("{} {}", item.count, item.item.name())],
            ),
            _ => crate::lang_msg("commands.item.target.failed", &[]),
        });
    }
    let (key, args): (&str, Vec<Text>) = match hit.as_slice() {
        [Target::Block(_, pos)] => {
            let mut args = vec![lit(total), lit(pos.x), lit(pos.y), lit(pos.z)];
            match (verb, known) {
                (Verb::Replace, Some(item)) => {
                    args.push(item_display_name(item));
                    ("commands.item.block.replace.success.known_item", args)
                }
                (Verb::Replace, None) => ("commands.item.block.replace.success", args),
                (Verb::Modify, _) => ("commands.item.block.modify.success", args),
            }
        }
        [Target::Entity(pid)] => {
            let mut args = vec![lit(total), crate::entity_display_name(&*ctx.server, *pid)];
            match (verb, known) {
                (Verb::Replace, Some(item)) => {
                    args.push(item_display_name(item));
                    ("commands.item.entity.replace.success.single.known_item", args)
                }
                (Verb::Replace, None) => ("commands.item.entity.replace.success.single", args),
                (Verb::Modify, _) => ("commands.item.entity.modify.success.single", args),
            }
        }
        _ => {
            let mut args = vec![lit(hit.len())];
            match (verb, known) {
                (Verb::Replace, Some(item)) => {
                    args.push(item_display_name(item));
                    ("commands.item.entity.replace.success.multiple.known_item", args)
                }
                (Verb::Replace, None) => ("commands.item.entity.replace.success.multiple", args),
                (Verb::Modify, _) => ("commands.item.entity.modify.success.multiple", args),
            }
        }
    };
    send_success(ctx, Text::translatable_with(key, args));
    Ok(())
}

fn lit(v: impl ToString) -> Text {
    Text::literal(v.to_string())
}

/// `ERROR_TARGET_INAPPLICABLE_SLOT[_UNNAMED_SLOT]` (ItemCommands).
fn no_such_target(spec: &SlotSpec) -> String {
    match spec {
        SlotSpec::Named { name, .. } => crate::lang_msg("commands.item.target.no_such_slot", &[name.as_str()]),
        SlotSpec::Inline(_) => crate::lang_msg("commands.item.target.no_such_slot.unnamed", &[]),
    }
}

/// `ERROR_SOURCE_INAPPLICABLE_SLOT[_UNNAMED_SLOT]` (ItemCommands).
fn no_such_source(spec: &SlotSpec) -> String {
    match spec {
        SlotSpec::Named { name, .. } => crate::lang_msg("commands.item.source.no_such_slot", &[name.as_str()]),
        SlotSpec::Inline(_) => crate::lang_msg("commands.item.source.no_such_slot.unnamed", &[]),
    }
}

/// The `<modifier>` argument node of `item modify` and of `from … [modifier]`.
fn modifier_arg() -> NodeKind {
    arg("modifier", modifier_kind())
}

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

/// `ResourceOrIdArgument.lootModifier` (`ResourceOrIdArgument.createGrammar`, ResourceOrIdArgument):
/// an `item_modifier` id, or the inline SNBT function form (`{type:…}`), which may hold spaces.
fn modifier_kind() -> ArgumentKind {
    ArgumentKind::LootModifier
}

/// `IntegerArgumentType.integer(1, 99)` (ItemCommands).
fn count_arg_kind() -> ArgumentKind {
    ArgumentKind::IntegerRange { min: Some(1), max: Some(99) }
}

// ---------------------------------------------------------------------------
// Argument resolution
// ---------------------------------------------------------------------------

fn count_arg(ctx: &CommandCtx, idx: usize) -> Result<i32, String> {
    ctx.parsed.args[idx]
        .parse::<i32>()
        .map_err(|_| format!("Expected integer, got '{}'", ctx.parsed.args[idx]))
}

/// `EntityArgument.getEntities(c, "targets")`: every selected entity (players and mobs), or a
/// bare player name.
fn entity_targets(ctx: &CommandCtx, idx: usize) -> Result<Vec<i32>, String> {
    let raw = &ctx.parsed.args[idx];
    if crate::selectors::EntitySelector::is_selector(raw) {
        let sel = crate::selectors::EntitySelector::parse(raw)
            .map_err(|e| format!("Argument '{raw}' is not a valid selector: {e}"))?;
        let ids: Vec<i32> = sel.resolve(ctx)?.into_iter().map(|e| e.id).collect();
        if ids.is_empty() {
            return Err(crate::lang_msg("argument.entity.notfound.entity", &[]));
        }
        return Ok(ids);
    }
    let id = crate::player_arg(ctx, raw).ok_or("player not found")?;
    Ok(vec![id])
}

/// `RandomizableContainerBlockEntity.getItem`/`setItem` run `unpackLootTable(null)` before a slot is
/// read or written (`RandomizableContainerBlockEntity`) — chests, trapped and
/// copper chests, barrels, shulkers, dispensers, droppers, hoppers and crafters — and so do
/// `DecoratedPotBlockEntity.getTheItem`/`setTheItem`. Every command path
/// that touches a block container calls this first, so a trial-chamber pot or a generated chest is
/// rolled exactly once, on first access.
pub(crate) fn roll_container_loot(server: &mut dyn CommandHost, level: LevelId, pos: BlockPos, kind: BlockContainer) {
    // Gated to the family above by `container_size` (`chest_loot.rs`), a no-op elsewhere.
    server.unpack_chest_loot_table(level, pos, None);
    if kind == BlockContainer::Pot {
        server.level_mut(level).world.ensure_decorated_pot(pos);
        server.unpack_pot_loot_table(level, pos);
    }
}

/// Only container vehicles expose inventory slots. The slice length is
/// authoritative (five for hopper carts, 27 for chest carts and boats).
pub(crate) fn vehicle_items(server: &dyn CommandHost, eid: i32) -> Option<&[ItemStack]> {
    use beichen_player::entity::store::EntData;
    match &server.entity_of(eid)?.data {
        EntData::Minecart(cart) if cart.is_container() => Some(&cart.items),
        EntData::Boat(boat) if boat.is_chest() => Some(&boat.items),
        _ => None,
    }
}

/// `Container.getContainerSize()` + `getItem(i)` for every slot — the whole
/// container a `/loot … insert|replace block` fills. `None` is
/// `Level.getBlockEntity(pos) instanceof Container` failing
/// (`LootCommand.getContainer`, LootCommand). A pot is rolled by
/// [`roll_container_loot`] before this reads it.
pub(crate) fn read_container(
    server: &dyn CommandHost,
    level: LevelId,
    pos: BlockPos,
    kind: BlockContainer,
) -> Vec<ItemStack> {
    (0..kind.size())
        .map(|slot| {
            read_container_slot(server, level, pos, kind, slot)
                .unwrap_or_else(|_| beichen_menu::empty_stack())
        })
        .collect()
}

/// `Container.setItem(i, stack)` for the slots `/loot … block` actually took:
/// `LootCommand.distributeToContainer` and `blockReplace` write only the slots they accept
/// (`LootCommand`), so `changed[i]` carries that answer per slot and an untouched slot
/// keeps its live value (a bookshelf's `last_interacted_slot`, a playing jukebox's song, a shelf's
/// `BLOCK_ACTIVATE` per write). `notify` is the per-write `setChanged`: `blockReplace` keeps it per
/// accepted slot, `blockDistribute` passes `false` and calls [`notify_container`] once per drop.
pub(crate) fn write_container(
    server: &mut dyn CommandHost,
    level: LevelId,
    pos: BlockPos,
    kind: BlockContainer,
    slots: &[ItemStack],
    changed: &[bool],
    notify: bool,
) {
    for (i, stack) in slots.iter().enumerate() {
        if i >= kind.size() {
            break;
        }
        if !changed.get(i).copied().unwrap_or(false) {
            continue;
        }
        let _ = write_block_slot(server, level, pos, i as i32, stack, notify);
    }
}

/// `Entity.getSlot(id).set(stack)` for a player — `false` when `getSlot`
/// returned null (the slot is inapplicable) or the validator rejected the
/// stack (`LootCommand.setSlots`, LootCommand).
pub(crate) fn entity_slot_set(server: &mut dyn CommandHost, pid: i32, id: i32, stack: &ItemStack) -> bool {
    let Some(p) = server.players().players.get(&pid) else { return false };
    let Some(eslot) = player_slot(p, id) else { return false };
    player_slot_set(server, pid, eslot, stack.clone())
}

/// `ItemParser.State.parse` (ItemParser) over the text of one item stack: the id, then an optional
/// `[name=value,!name,…]` list. Returns the length the item spans. An error is vanilla's key, its arguments and the offset
/// into `text` it reports at. A component value is read as SNBT and decoded as `readComponent` does, so a malformed value
/// fails the parse here, not in the handler.
pub(crate) fn item_stack_extent(text: &str) -> Result<usize, (&'static str, Vec<String>, usize)> {
    let id_len = crate::identifier_len(text);
    let id = crate::normalize_component_name(&text[..id_len]);
    if Item::from_name(&id).is_none() {
        return Err(("argument.item.id.invalid", vec![id], 0));
    }
    let bytes = text.as_bytes();
    let mut at = id_len;
    if bytes.get(at) != Some(&b'[') {
        return Ok(at);
    }
    at += 1;
    let mut seen: Vec<i32> = Vec::new();
    while at < text.len() && bytes[at] != b']' {
        // The loop is entered on the first non-`]` character (a space included), and the
        // component type is read there: `[ ]` reads the empty type `minecraft:` at the `]`,
        // it is not an empty component list.
        at = skip_spaces(text, at);
        let removed = bytes.get(at) == Some(&b'!');
        if removed {
            at += 1;
        }
        // `readComponentType`: the identifier, then the registry lookup, at the name's start on failure.
        let name_at = at;
        let name_len = crate::identifier_len(&text[at..]);
        let name = crate::normalize_component_name(&text[at..at + name_len]);
        let Some(component) = mc_protocol::item::component_id(&name) else {
            return Err(("arguments.item.component.unknown", vec![name], name_at));
        };
        if seen.contains(&component) {
            // Suggestions still use the reader position after the name.
            // Only the syntax exception discards this offset.
            return Err(("arguments.item.component.repeated", vec![name], name_at + name_len));
        }
        seen.push(component);
        at = skip_spaces(text, name_at + name_len);
        if !removed {
            if bytes.get(at) != Some(&b'=') {
                return Err(("parsing.expected", vec!["=".to_string()], at));
            }
            at = skip_spaces(text, at + 1);
            let value_at = at;
            let (tag, used) = mc_nbt::snbt::parse_prefix(&text[at..])
                .map_err(|e| (crate::VERBATIM_KEY, vec![e.message], at + e.pos))?;
            crate::tag_to_component(&name, &tag)
                .map_err(|why| ("arguments.item.component.malformed", vec![name.clone(), why], value_at))?;
            at = skip_spaces(text, at + used);
        }
        if bytes.get(at) != Some(&b',') {
            break;
        }
        at = skip_spaces(text, at + 1);
        if at >= text.len() {
            return Err(("arguments.item.component.expected", Vec::new(), at));
        }
    }
    if bytes.get(at) != Some(&b']') {
        return Err(("parsing.expected", vec!["]".to_string()], at));
    }
    Ok(at + 1)
}

/// `StringReader.skipWhitespace` over the ASCII blanks an argument token can hold.
fn skip_spaces(text: &str, at: usize) -> usize {
    at + text[at..].len() - text[at..].trim_start_matches(' ').len()
}

/// `ItemArgument.getItem(c, "item").createItemStack(count)` — the parsed
/// `item_stack` token (item + component patch) as a wire stack. Shares the
/// `/give` component codec, so the same component subset is accepted.
pub(crate) fn item_arg(ctx: &CommandCtx, idx: usize, count: i32) -> Result<ItemStack, String> {
    let token = &ctx.parsed.args[idx];
    let (name, mut patch) = match token.find('[') {
        Some(i) if token.ends_with(']') => {
            let patch = crate::parse_component_patch(&token[i + 1..token.len() - 1])
                .map_err(|e| format!("bad components: {e}"))?;
            (token[..i].to_string(), patch)
        }
        _ => (token.clone(), Default::default()),
    };
    let full = crate::normalize_component_name(&name);
    // `ItemParser.readItem` (`ItemParser`): the cursor is reset to the id's start before the error.
    let item = Item::from_name(&full).ok_or_else(|| {
        crate::parse_error(ctx, ctx.arg_start(idx), "argument.item.id.invalid", &[&full])
    })?;
    // Vanilla applies each parsed component with `ItemStack.set`: the patch is
    // the difference from the item prototype (`/give` shares this path).
    crate::apply_prototype_defaults(item, &mut patch);
    let mut stack = ItemStack { item, count, patch };
    // `ItemInput.createItemStack` — `arguments.item.overstacked`.
    let max = beichen_menu::max_stack_size(&stack);
    if count > max {
        return Err(crate::lang_msg("arguments.item.overstacked", &[item.name(), &max.to_string()]));
    }
    // `new ItemStack(Items.AIR, 1)` is empty (`ItemStack.isEmpty`,
    // ItemStack): zero the count so the slot stores the
    // canonical empty value.
    if item == Item::AIR {
        stack.count = 0;
    }
    Ok(stack)
}

/// `Entity.getSlot(slot).set(stack)` for one target: a player's inventory or equipment slot, or a
/// mob's equipment (the LootCommand.setSlots rules, which also broadcast the equipment). `false` when
/// the slot does not apply to the target or the set was rejected, which is not a change.
pub(crate) fn set_one_entity_slot(server: &mut dyn CommandHost, pid: i32, slot: i32, stack: &ItemStack) -> bool {
    if !server.players().players.contains_key(&pid) {
        return crate::loot_cmds::set_entity_slot(server, pid, slot, stack);
    }
    let Some(p) = server.players().players.get(&pid) else { return false };
    let Some(eslot) = player_slot(p, slot) else { return false };
    // `slotAccess.set(itemStack.copy())`.
    if !player_slot_set(server, pid, eslot, stack.clone()) {
        return false;
    }
    // Player slots can move the craft grid: `slotsChanged(inventory)` (`InventoryMenu.slotsChanged`).
    if matches!(eslot, EntitySlot::Crafting(_)) {
        recompute_craft_grid(server, pid);
    }
    // `serverPlayer.containerMenu.broadcastChanges()`: the *current* menu, or container 0.
    broadcast_menu_changes(server, pid);
    true
}

/// Inline commands use `type` in 26.4, not the `function` key accepted
/// by older datapack files. Apply the same rule to every sequence member.
pub(crate) fn inline_modifier(value: &mut serde_json::Value) -> Result<mc_loot::LootFunction, String> {
    fn single(v: &mut serde_json::Value) -> Result<mc_loot::LootFunction, String> {
        if let Some(map) = v.as_object_mut() {
            if !map.contains_key("type") {
                return Err("No key type in modifier".into());
            }
            map.remove("function");
        }
        mc_loot::parse_item_modifier(v).map_err(|e| e.to_string())
    }
    if let Some(values) = value.as_array_mut() {
        let functions = values.iter_mut().map(single).collect::<Result<Vec<_>, _>>()?;
        Ok(mc_loot::LootFunction::Sequence { functions, conditions: Vec::new() })
    } else {
        single(value)
    }
}

/// `ResourceOrIdArgument.Result.parse` for a `<modifier>` operand: the registry element for an id,
/// or the inline SNBT value decoded as a loot function.
fn resolve_modifier(ctx: &CommandCtx, raw: &str) -> Result<std::sync::Arc<mc_loot::LootFunction>, String> {
    // The grammar's `id` alternative comes first (`Term.alternative(id, value)`).
    if raw.parse::<mc_protocol::Identifier>().is_ok() {
        let full = if raw.contains(':') { raw.to_string() } else { format!("minecraft:{raw}") };
        let no_such = || {
            crate::lang_msg("argument.resource_or_id.no_such_element", &[&full, "minecraft:item_modifier"])
        };
        let id: mc_protocol::Identifier = full.parse().map_err(|_| no_such())?;
        return ctx.server.core().item_modifiers.get(&id).ok_or_else(no_such);
    }
    let failed = |msg: &dyn std::fmt::Display| {
        crate::lang_msg("argument.resource_or_id.failed_to_parse", &[&msg.to_string()])
    };
    // `ResourceOrIdArgument.OPS` is `NbtOps`, so the inline value is SNBT; the function codec then reads it as JSON.
    let tag = mc_nbt::snbt::parse(raw).map_err(|e| failed(&e))?;
    inline_modifier(&mut mc_nbt::nbt_to_json(&tag)).map(std::sync::Arc::new).map_err(|e| failed(&e))
}

/// `serverPlayer.containerMenu.broadcastChanges()` in this port's terms.
pub(crate) fn broadcast_menu_changes(server: &mut dyn CommandHost, pid: i32) {
    if server.players().players.get(&pid).and_then(|p| p.open_menu.as_ref()).is_some() {
        server.broadcast_open_menu(pid);
    } else {
        server.broadcast_inventory(pid);
    }
}

/// `InventoryMenu.slotsChanged(Player.inventory)` — rebuild the 2x2 craft
/// result from the persisted grid (`player_menu_with_grid` is the transient
/// container-0 menu the click path uses for exactly this).
pub(crate) fn recompute_craft_grid(server: &mut dyn CommandHost, pid: i32) {
    server.recompute_craft_grid(pid);
}

/// `ItemStack.getDisplayName` (ItemStack): the hover name
/// wrapped in square brackets (`ComponentUtils.wrapInSquareBrackets`, the
/// `chat.square_brackets` translation). Every `ItemCommands` and `GiveCommand`
/// reply names the item with this, e.g. `Gave 1 [Diamond Sword] to …`.
pub fn item_display_name(stack: &ItemStack) -> Text {
    Text::translatable_with("chat.square_brackets", vec![item_hover_name(stack)])
}

/// `ItemStack.getHoverName` (ItemStack): `getCustomName()` —
/// `CUSTOM_NAME`, else a non-blank written-book title (ItemStack)
/// — else `getItemName()` = `ITEM_NAME`, else the item's description id
/// (`item.minecraft.*` / `block.minecraft.*`).
pub(crate) fn item_hover_name(stack: &ItemStack) -> Text {
    use mc_protocol::item::DataComponent;
    use mc_protocol::text::TextContent;
    let is_empty_text = |t: &Text| matches!(&t.content, TextContent::Text(s) if s.is_empty()) && t.extra.is_empty();
    if let Some(DataComponent::Component(t)) = beichen_menu::patched_id(stack, mc_data::components::CUSTOM_NAME) {
        if !is_empty_text(t) {
            return (**t).clone();
        }
    }
    if let Some(DataComponent::WrittenBookContent(book)) = beichen_menu::patched_id(stack, mc_data::components::WRITTEN_BOOK_CONTENT) {
        if !book.title.raw.chars().all(char::is_whitespace) {
            return Text::literal(book.title.raw.clone());
        }
    }
    if let Some(DataComponent::Component(t)) = beichen_menu::patched_id(stack, mc_data::components::ITEM_NAME) {
        if !is_empty_text(t) {
            return (**t).clone();
        }
    }
    item_description_text(stack)
}

/// `Item.getDescriptionId()` as a translatable: `block.` or `item.` plus the registry id, so a stone reads as
/// `block.minecraft.stone`. This is `ItemStack.getItemName`, which `ItemEntity.getName` uses for an item entity
/// (`ItemEntity`); unlike the hover name it ignores the stack's own custom name.
pub(crate) fn item_description_text(stack: &ItemStack) -> Text {
    let name = stack.item.name();
    let key = name.replacen(':', ".", 1);
    if mc_data::block::Block::from_name(name).is_some() {
        Text::translatable(format!("block.{key}"))
    } else {
        Text::translatable(format!("item.{key}"))
    }
}

#[cfg(test)]
mod display_name_tests {
    use super::*;
    use mc_protocol::item::{DataComponent, DataComponentPatch, Filterable, WrittenBookContent};
    use mc_protocol::text::{TextArg, TextContent};

    fn bracketed_hover(stack: &ItemStack) -> Text {
        let t = item_display_name(stack);
        match &t.content {
            TextContent::Translatable { key, args, .. } => {
                assert_eq!(key, "chat.square_brackets", "ItemStack.getDisplayName wraps in brackets");
                match args.as_slice() {
                    [TextArg::Component(hover)] => (**hover).clone(),
                    other => panic!("expected one component arg, got {other:?}"),
                }
            }
            other => panic!("expected chat.square_brackets, got {other:?}"),
        }
    }

    /// `ItemStack.getCustomName` (ItemStack): a written book's
    /// non-blank title is its hover name, shown inside the brackets.
    #[test]
    fn written_book_title_is_the_hover_name() {
        let item = mc_data::item::Item::from_name("minecraft:written_book").expect("item");
        let mut patch = DataComponentPatch::default();
        assert!(patch.set_named(
            "written_book_content",
            DataComponent::WrittenBookContent(WrittenBookContent {
                title: Filterable::raw("T".to_string()),
                author: "A".to_string(),
                generation: 0,
                pages: Vec::new(),
                resolved: false,
            }),
        ));
        let stack = ItemStack { item, count: 1, patch };
        let hover = bracketed_hover(&stack);
        assert!(matches!(&hover.content, TextContent::Text(s) if s == "T"), "hover: {hover:?}");
    }

    /// No custom name, no title: the description id, as `Item.getName`.
    #[test]
    fn plain_block_item_uses_its_description_id() {
        let item = mc_data::item::Item::from_name("minecraft:stone").expect("item");
        let stack = ItemStack { item, count: 1, patch: DataComponentPatch::default() };
        let hover = bracketed_hover(&stack);
        assert!(
            matches!(&hover.content, TextContent::Translatable { key, .. } if key == "block.minecraft.stone"),
            "hover: {hover:?}"
        );
    }

    #[test]
    fn empty_root_with_extra_is_preserved_as_hover_name() {
        let item = mc_data::item::Item::from_name("minecraft:diamond_sword").expect("item");
        let mut patch = DataComponentPatch::default();
        let text = Text::literal("").then(Text::literal("Excalibur"));
        assert!(patch.set_named("custom_name", DataComponent::Component(Box::new(text.clone()))));
        let stack = ItemStack { item, count: 1, patch };
        assert_eq!(bracketed_hover(&stack).to_plain(), "Excalibur");

        let mut patch = DataComponentPatch::default();
        assert!(patch.set_named("item_name", DataComponent::Component(Box::new(text))));
        let stack = ItemStack { item, count: 1, patch };
        assert_eq!(bracketed_hover(&stack).to_plain(), "Excalibur");
    }

    #[test]
    fn item_stack_extent_stops_after_the_repeated_name() {
        for text in ["minecraft:stone[damage=5,damage=6]", "minecraft:stone[damage=5,!damage]"] {
            let err = item_stack_extent(text).unwrap_err();
            assert_eq!(err.0, "arguments.item.component.repeated");
            assert_eq!(err.1, vec!["minecraft:damage".to_string()]);
            assert_eq!(err.2, text.rfind("damage").unwrap() + "damage".len());
        }
    }

    #[test]
    fn item_stack_extent_rejects_whitespace_only_brackets() {
        // `[ ]` enters the component loop on the space and reads the empty component
        // type at the `]`: unknown component `minecraft:` at the bracket's end.
        let err = item_stack_extent("minecraft:stone[ ]").unwrap_err();
        assert_eq!(err.0, "arguments.item.component.unknown");
        assert_eq!(err.1, vec!["minecraft:".to_string()]);
        assert_eq!(err.2, "minecraft:stone[ ]".len() - 1);
        // The truly empty list reads no component at all.
        assert_eq!(item_stack_extent("minecraft:stone[]").unwrap(), "minecraft:stone[]".len());
    }
}
