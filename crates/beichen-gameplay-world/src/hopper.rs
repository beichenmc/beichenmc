//! `HopperBlockEntity` item transfer (26.3, `world/level/block/entity/HopperBlockEntity`):
//! `pushItemsTick`, `tryMoveItems`, `ejectItems`, `suckInItems`
//! `addItem` / `tryMoveInItem`, `getContainerAt`, `getItemsAtAndAbove`.
//!
//! Every hopper ticks in the `BLOCK_ENTITIES` phase. A transfer sets an 8-tick cooldown. Each change to
//! a container runs `BlockEntity.setChanged`, which updates the comparators that read it
//! (`behavior::block_entity_changed`).
//!
//! Endpoints (`getContainerAt`): a block container (chest, double chest as one 54-slot container,
//! barrel, shulker, hopper, dispenser, dropper, the furnace family and brewing stand from their runtime
//! state) or, when the cell holds no block container, a chest or hopper minecart on the cell.
//! Worldly containers use their face slots (`WorldlyContainer.getSlotsForFace`, `canPlaceItemThroughFace`,
//! `canTakeItemThroughFace`): the furnace and brewing stand from `AbstractFurnaceBlockEntity:
//! 53-55,305-313` and `BrewingStandBlockEntity`.
//!
//! Not modelled: the jukebox and chiseled-bookshelf endpoints (their runtime writes carry sound and
//! state side effects), the crafter and composter endpoints, and the random pick among several minecarts
//! on one cell (`level.getRandom().nextInt`). The brewing potion-input rule uses an item list, not the
//! `PotionIngredient` recipe set.

use crate::host::WorldOps as _;
use beichen_world::blocks::analog::container_size;
use beichen_world::blocks::{dir, prop};
use beichen_world::items_nbt::{empty_stack, items_from_be, items_to_be};
use beichen_world::list_container::stack_max_stack_size;
use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::ItemStack;

use beichen_state::level::LevelId;

/// `HopperBlockEntity` inventory size (`getContainerSize` = 5).
pub const HOPPER_SIZE: usize = 5;
/// `setCooldown(8)` after a transfer (`HopperBlockEntity`).
const TRANSFER_COOLDOWN: i32 = 8;
/// `HopperBlockEntity.tickedGameTime`: the game time of the hopper's last
/// `pushItemsTick`. Vanilla keeps it in memory only; the port's hopper state is the
/// block-entity compound, so it rides along there (a save then load leaves every hopper
/// with the same value, which is the same `0 >= 0` skip vanilla starts from).
const TICKED_GAME_TIME: &str = "TickedGameTime";

/// Generic block-entity byte tag (`= 1`) that refuses automation transfers
/// (hopper push/pull and container inserts) for the tagged container.
/// Written by guests through the generic world-nbt block-entity surface;
/// unknown to vanilla chest load, so unprotected containers are untouched.
pub const LOCK_TRANSFERS_TAG: &str = "beichen:lock_transfers";

fn be_lock_transfers(be: Option<&Compound>) -> bool {
    be.is_some_and(|be| matches!(be.get(LOCK_TRANSFERS_TAG), Some(Tag::Byte(b)) if *b != 0))
}

/// Whether the loaded container refuses automation transfers: a paired
/// container is locked when either half carries [`LOCK_TRANSFERS_TAG`]
/// (the halves are one container); minecarts carry no block-entity tag.
fn loaded_lock_transfers(
    server: &beichen_state::ServerState,
    level: LevelId,
    loaded: &Loaded,
) -> bool {
    match loaded.place {
        Place::Block(pos) => be_lock_transfers(server.level(level).world.block_entity(pos)),
        Place::Pair(a, b) => {
            be_lock_transfers(server.level(level).world.block_entity(a))
                || be_lock_transfers(server.level(level).world.block_entity(b))
        }
        Place::Cart(_) => false,
    }
}

/// `Hopper.SUCK_AABB` = `Block.column(16, 11, 32)` (`Hopper`) on the hopper's cell.
fn suck_box(pos: BlockPos) -> Aabb {
    Aabb::new(pos.x as f64, pos.y as f64 + 11.0 / 16.0, pos.z as f64, pos.x as f64 + 1.0, pos.y as f64 + 2.0, pos.z as f64 + 1.0)
}

/// `ItemStack.isSameItemSameComponents`.
fn same_stack(a: &ItemStack, b: &ItemStack) -> bool {
    a.item == b.item && a.patch == b.patch
}

/// Where a container lives, for the write-back.
#[derive(Clone, Copy, Debug)]
enum Place {
    /// A block-entity container at one cell.
    Block(BlockPos),
    /// A double chest: the first half, then the second (`CompoundContainer`, slots 0..27 then 27..54).
    Pair(BlockPos, BlockPos),
    /// A chest or hopper minecart by entity id.
    Cart(i32),
}

/// The rules a container's slots obey.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Plain,
    /// `ShulkerBoxBlockEntity` (`ShulkerBoxBlockEntity.canPlaceItemThroughFace` refuses items that cannot fit inside).
    Shulker,
    Furnace,
    Brewing,
    /// `CrafterBlockEntity`: the mask of disabled slots (bit i = slot i, `CrafterBlockEntity-…`).
    Crafter(u16),
    /// `JukeboxBlockEntity` (one slot; `canPlaceItem` needs `JUKEBOX_PLAYABLE`).
    Jukebox,
    /// `ChiseledBookShelfBlockEntity` (six slots, `ListBackedContainer.canPlaceItem`).
    Bookshelf,
    /// `ComposterBlock.InputContainer` (level below 7): one compostable item through the UP face
    /// (`ComposterBlock-…`). Storing it runs `addLayer` and the 1500 event.
    ComposterIn,
    /// `ComposterBlock.OutputContainer` (level 8): one bone meal through the DOWN face. Emptying it sets the
    /// composter back to level 0 (`ComposterBlock-…`).
    ComposterOut,
}

/// A container read for one transfer.
struct Loaded {
    place: Place,
    kind: Kind,
    items: Vec<ItemStack>,
}

/// Zero-allocation slot iterator for [`face_slots`].
enum FaceSlots {
    Fixed(std::slice::Iter<'static, usize>),
    Range(std::ops::Range<usize>),
}

impl Iterator for FaceSlots {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        match self {
            FaceSlots::Fixed(it) => it.next().copied(),
            FaceSlots::Range(r) => r.next(),
        }
    }
}

/// The face slots of a worldly container (`getSlotsForFace`), or all slots for a plain one.
#[inline]
fn face_slots(kind: Kind, size: usize, face: u8) -> FaceSlots {
    match kind {
        Kind::Furnace => FaceSlots::Fixed(match face {
            dir::UP => [0usize].iter(),
            dir::DOWN => [2usize, 1].iter(),
            _ => [1usize].iter(),
        }),
        Kind::Brewing => FaceSlots::Fixed(match face {
            dir::UP => [3usize].iter(),
            dir::DOWN => [0usize, 1, 2, 3].iter(),
            _ => [0usize, 1, 2, 4].iter(),
        }),
        Kind::Plain | Kind::Shulker | Kind::Crafter(_) | Kind::Jukebox | Kind::Bookshelf => {
            FaceSlots::Range(0..size)
        }
        Kind::ComposterIn => {
            if face == dir::UP {
                FaceSlots::Fixed([0usize].iter())
            } else {
                FaceSlots::Range(0..0)
            }
        }
        Kind::ComposterOut => {
            if face == dir::DOWN {
                FaceSlots::Fixed([0usize].iter())
            } else {
                FaceSlots::Range(0..0)
            }
        }
    }
}

/// `canPlaceItem(slot, stack)` of the worldly kinds (before the face gate).
fn can_place_slot(kind: Kind, items: &[ItemStack], slot: usize, stack: &ItemStack) -> bool {
    match kind {
        Kind::Plain => true,
        Kind::Shulker => beichen_menu::bundle::can_fit_inside_container_items(&stack.item),
        // `AbstractFurnaceBlockEntity.canPlaceItem`: result never; fuel only for a
        // `minecraft:cooking_fuel` item or a bucket; input anything.
        Kind::Furnace => match slot {
            2 => false,
            1 => beichen_menu::cooking::fuel_values().is_fuel(stack) || (stack.item.name() == "minecraft:bucket" && items[1].item.name() != "minecraft:bucket"),
            _ => true,
        },
        // `BrewingStandBlockEntity.canPlaceItem`: fuel by the `brewing_fuel` component, the
        // ingredient by the brewing table's reagents, a bottle by `isPotionInput`.
        Kind::Brewing => match slot {
            4 => beichen_menu::brewing::fuel_may_place_item(stack),
            3 => beichen_menu::brewing::VANILLA.is_ingredient(stack),
            _ => items[slot].is_empty() && beichen_menu::brewing::potion_may_place_item(stack),
        },
        // `CrafterBlockEntity.canPlaceItem` (`CrafterBlockEntity`): a disabled slot refuses; a
        // full slot refuses; an empty slot takes; a filled slot takes only when no later enabled slot is
        // empty or holds a smaller copy of the same stack (`smallerStackExist`).
        Kind::Crafter(mask) => {
            let disabled = |i: usize| (mask >> i) & 1 == 1;
            if disabled(slot) {
                return false;
            }
            let cur = &items[slot];
            if cur.is_empty() {
                return true;
            }
            if cur.count >= stack_max_stack_size(cur) {
                return false;
            }
            let smaller = ((slot + 1)..9).any(|i| {
                !disabled(i) && (items[i].is_empty() || (items[i].count < cur.count && same_stack(&items[i], cur)))
            });
            !smaller
        }
        // `JukeboxBlockEntity.canPlaceItem`: a playable record into an empty slot.
        Kind::Jukebox => items[slot].is_empty() && beichen_world::jukebox::song_of_item(stack.item).is_some(),
        // `ListBackedContainer.canPlaceItem` (`ListBackedContainer`) with the bookshelf's
        // `acceptsItemType` (`#minecraft:bookshelf_books`) and a one-book slot.
        Kind::Bookshelf => items[slot].is_empty() && mc_data::tags::item_contains("bookshelf_books", stack.item.0),
        // `InputContainer.canPlaceItemThroughFace` (`ComposterBlock:…`): a compostable item.
        Kind::ComposterIn => beichen_world::blocks::misc::compostable_layers(stack.item.name()).is_some(),
        Kind::ComposterOut => false,
    }
}

/// `canTakeItemThroughFace` of the worldly kinds.
fn can_take_slot(kind: Kind, slot: usize, stack: &ItemStack, face: u8) -> bool {
    match kind {
        Kind::Plain | Kind::Shulker | Kind::Crafter(_) | Kind::Jukebox | Kind::Bookshelf => true,
        Kind::ComposterIn => false,
        // `OutputContainer.canTakeItemThroughFace`: bone meal, from the DOWN face.
        Kind::ComposterOut => face == dir::DOWN && stack.item.name() == "minecraft:bone_meal",
        Kind::Furnace => !(face == dir::DOWN && slot == 1) || beichen_world::furnace::fuel_takeable_from_bottom(stack),
        // `BrewingStandBlockEntity.canTakeItemThroughFace`: slot 3 only gives up glass bottles, from any face.
        Kind::Brewing => slot != 3 || stack.item.name() == "minecraft:glass_bottle",
    }
}

/// `Level.tickBlockEntities` visits a chunk's registered tickers only, and each iteration still
/// passes `Level.shouldTickBlocksAt` (`Level`). An installed-but-unpromoted
/// (`Decorated`/ring) chunk registers no ticker, so a hopper there is not live yet.
fn may_tick(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    server.level(level).world.should_tick_block_entity_at(pos)
}

/// `Level.getBlockEntity` materializes the BE in any generation-FULL chunk, even when its ticker is dormant
/// (`Level`, `ChunkStatusTasks`). Hydrate the port's typed projection on first
/// hopper access; `store` then writes the same object and persists it, while `should_tick_block_entity_at`
/// still keeps a cold object from ticking.
fn ensure_typed_container(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let name: &'static str = server.level(level).world.block_state(pos).block().name();
    match name {
        "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker" => server.level_mut(level).world.ensure_furnace(pos),
        "minecraft:brewing_stand" => server.level_mut(level).world.ensure_brewing_stand(pos),
        "minecraft:jukebox" => server.level_mut(level).world.ensure_jukebox(pos),
        "minecraft:chiseled_bookshelf" => server.level_mut(level).world.ensure_chiseled_bookshelf(pos),
        _ => {}
    }
}

/// `HopperBlockEntity.getContainerAt` for the cell `pos`: the block container (with its kind and items),
/// else the minecart on the cell.
fn container_at(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> Option<Loaded> {
    let before = server.level(level).world.block_state(pos);
    let before_name = before.block().name();
    let is_chest = beichen_world::blocks::misc::is_chest_family(before_name);
    let is_furnace = matches!(before_name, "minecraft:furnace" | "minecraft:blast_furnace" | "minecraft:smoker");
    let is_special = is_chest
        || is_furnace
        || matches!(
            before_name,
            "minecraft:brewing_stand"
                | "minecraft:jukebox"
                | "minecraft:chiseled_bookshelf"
                | "minecraft:composter"
                | "minecraft:crafter"
        );
    let plain_size = if !is_special { container_size(before_name) } else { None };
    if is_special || plain_size.is_some() {
        // `RandomizableContainerBlockEntity.getItems`/`getItem` roll a pending loot table before the items
        // are read. A double chest's halves are two containers, so each rolls its own table.
        if is_chest && matches!(prop(before, "type"), Some("left") | Some("right")) {
            let partner = beichen_world::blocks::connect::offset(pos, beichen_world::blocks::misc::chest_connected_dir(before));
            crate::chest_loot::unpack_loot_table(server, level, partner, None);
        }
        crate::chest_loot::unpack_loot_table(server, level, pos, None);
        ensure_typed_container(server, level, pos);
        let world = &server.level(level).world;
        let state = world.block_state(pos);
        let name = state.block().name();
        if name == "minecraft:furnace" || name == "minecraft:blast_furnace" || name == "minecraft:smoker" {
            let items = match world.furnace(pos) {
                Some(f) => f.items.to_vec(),
                None => world.block_entity(pos).map_or_else(|| vec![empty_stack(); 3], |be| items_from_be(be, 3)),
            };
            return Some(Loaded { place: Place::Block(pos), kind: Kind::Furnace, items });
        }
        if name == "minecraft:brewing_stand" {
            let items = match world.brewing_stand(pos) {
                Some(b) => b.items.to_vec(),
                None => world.block_entity(pos).map_or_else(|| vec![empty_stack(); 5], |be| items_from_be(be, 5)),
            };
            return Some(Loaded { place: Place::Block(pos), kind: Kind::Brewing, items });
        }
        if beichen_world::blocks::misc::is_chest_family(name) && matches!(prop(state, "type"), Some("left") | Some("right")) {
            // A paired chest is one container of 54 slots; the half at `pos` comes first.
            let partner = beichen_world::blocks::connect::offset(pos, beichen_world::blocks::misc::chest_connected_dir(state));
            let mut items = world.block_entity(pos).map_or_else(|| vec![empty_stack(); 27], |be| items_from_be(be, 27));
            items.extend(world.block_entity(partner).map_or_else(|| vec![empty_stack(); 27], |be| items_from_be(be, 27)));
            return Some(Loaded { place: Place::Pair(pos, partner), kind: Kind::Plain, items });
        }
        if name == "minecraft:jukebox" {
            let item = world.jukebox(pos).map(|j| j.item.clone()).unwrap_or_else(empty_stack);
            return Some(Loaded { place: Place::Block(pos), kind: Kind::Jukebox, items: vec![item] });
        }
        if name == "minecraft:chiseled_bookshelf" {
            let items = world.chiseled_bookshelf(pos).map_or_else(|| vec![empty_stack(); 6], |b| b.slot_items().to_vec());
            return Some(Loaded { place: Place::Block(pos), kind: Kind::Bookshelf, items });
        }
        if name == "minecraft:composter" {
            // `ComposterBlock.getContainer` (`ComposterBlock`): level 8 gives the bone meal output, below
            // 7 the one-slot input, and 7 an empty container (no slots, so nothing moves).
            let level = beichen_world::blocks::misc::composter_level(state);
            return Some(if level == 8 {
                Loaded { place: Place::Block(pos), kind: Kind::ComposterOut, items: vec![ItemStack { item: mc_data::item::Item::from_name("minecraft:bone_meal").expect("bone meal"), count: 1, patch: Default::default() }] }
            } else if level < 7 {
                Loaded { place: Place::Block(pos), kind: Kind::ComposterIn, items: vec![empty_stack()] }
            } else {
                Loaded { place: Place::Block(pos), kind: Kind::Plain, items: Vec::new() }
            });
        }
        if name == "minecraft:crafter" {
            let be = world.block_entity(pos).cloned().unwrap_or_default();
            let mask = beichen_world::items_nbt::crafter_disabled_slots(&be)
                .iter()
                .enumerate()
                .fold(0u16, |m, (i, &d)| if d { m | (1 << i) } else { m });
            return Some(Loaded { place: Place::Block(pos), kind: Kind::Crafter(mask), items: items_from_be(&be, 9) });
        }
        if let Some(size) = container_size(name) {
            let items = world.block_entity(pos).map_or_else(|| vec![empty_stack(); size], |be| items_from_be(be, size));
            let kind = if name == "minecraft:shulker_box" || name.ends_with("_shulker_box") {
                Kind::Shulker
            } else {
                Kind::Plain
            };
            return Some(Loaded { place: Place::Block(pos), kind, items });
        }
    }
    // `getEntityContainer`: a chest or hopper minecart whose box overlaps the cell.
    // Query the spatial entity grid instead of linearly scanning all carts in the level.
    let entities = &server.level(level).entities;
    if entities.container_cart_eids().is_empty() {
        return None;
    }
    let cell = Aabb::new(pos.x as f64, pos.y as f64, pos.z as f64, pos.x as f64 + 1.0, pos.y as f64 + 1.0, pos.z as f64 + 1.0);
    let nearby = server.level_mut(level).entities.nearby_entity_eids_in_order(cell);
    let entities = &server.level(level).entities;
    let cart_eid = nearby.into_iter().find(|&eid| {
        entities.get(eid).is_some_and(|e| {
            !e.removed
                && matches!(
                    &e.data,
                    beichen_player::entity::store::EntData::Minecart(c)
                        if matches!(
                            c.kind,
                            beichen_player::entity::vehicle::MinecartKind::Chest
                                | beichen_player::entity::vehicle::MinecartKind::Hopper
                        )
                )
                && crate::piston_entities::store_box(e).intersects(&cell)
        })
    })?;
    // `MH-103`: unpack any pending loot table BEFORE reading/inserting into the cart's
    // inventory so later unpacking never overwrites hopper-inserted items.
    crate::chest_loot::unpack_entity_loot_table(server, cart_eid, None);
    let e = server.level(level).entities.get(cart_eid)?;
    if let beichen_player::entity::store::EntData::Minecart(cart) = &e.data {
        Some(Loaded { place: Place::Cart(cart_eid), kind: Kind::Plain, items: cart.items.clone() })
    } else {
        None
    }
}

/// Write `items` back to a container and run `BlockEntity.setChanged` on its cell(s).
fn store(server: &mut beichen_state::ServerState, level: LevelId, loaded: &Loaded) {
    match loaded.place {
        Place::Cart(eid) => {
            if let Some(e) = server.level_mut(level).entities.get_mut(eid) {
                if let beichen_player::entity::store::EntData::Minecart(cart) = &mut e.data {
                    cart.items = loaded.items.clone();
                }
            }
            return;
        }
        Place::Block(pos) => {
            match loaded.kind {
                Kind::Jukebox => {
                    let item = loaded.items[0].clone();
                    crate::jukebox::set_the_item(&mut server.level_ctx(level), pos, item);
                }
                Kind::Bookshelf => {
                    // `ChiseledBookShelfBlockEntity.setItem`/`removeItem`: each slot that changed
                    // (including non-empty count deltas such as 2 -> 1) goes through the host put or take,
                    // which also writes the flags.
                    let old = server.level(level).world.chiseled_bookshelf(pos).map(|b| b.slot_items().to_vec()).unwrap_or_default();
                    for slot in 0..loaded.items.len().min(old.len()) {
                        let (was, now) = (&old[slot], &loaded.items[slot]);
                        if was == now {
                            continue;
                        }
                        use beichen_world::access::LevelAccess as _;
                        let mut ctx = server.level_ctx(level);
                        if now.is_empty() {
                            if let Some((_, new_state)) = ctx.world_mut().chiseled_take_book(pos, slot) {
                                crate::chiseled_bookshelf::write_flags(&mut ctx, pos, new_state);
                            }
                        } else {
                            let new_state = ctx.world_mut().chiseled_put_book(pos, slot, now.clone());
                            crate::chiseled_bookshelf::write_flags(&mut ctx, pos, new_state);
                        }
                    }
                }
                Kind::Crafter(_) => write_plain(server, level, pos, &loaded.items),
                Kind::ComposterIn => {
                    // `InputContainer.setChanged` (`ComposterBlock:…`): the item is spent into `addLayer`, then
                    // `levelEvent(1500, pos, newState != state ? 1 : 0)`.
                    if let Some(layers) = loaded.items.first().and_then(|s| beichen_world::blocks::misc::compostable_layers(s.item.name())) {
                        let before = server.level(level).world.block_state(pos);
                        let after = beichen_world::blocks::misc::composter_add_item(&mut server.level_ctx(level), pos, before, &layers, None);
                        crate::entities::broadcast_level_event(server, level, 1500, pos, i32::from(after != before));
                    }
                }
                Kind::ComposterOut => {
                    // `OutputContainer.setChanged` (`ComposterBlock:…`): the output is empty, so the composter
                    // is emptied (`ComposterBlock.empty`, level 0).
                    if loaded.items.first().is_none_or(|s| s.is_empty()) {
                        let state = server.level(level).world.block_state(pos);
                        beichen_world::blocks::misc::composter_output_emptied(&mut server.level_ctx(level), pos, state);
                    }
                }
                Kind::Furnace => {
                    let world = &mut server.level_mut(level).world;
                    let block_id = world.block_state(pos).block().name().to_string();
                    // `Container.setItem` per slot → `AbstractFurnaceBlockEntity.setItem`: an input change
                    // re-reads `cookingTotalTime` from the recipe, the same as a player's click or `item replace`.
                    if let (Some(kind), Some(f)) = (crate::furnace::furnace_kind_of(&block_id), world.furnace_mut(pos)) {
                        let recipes = crate::furnace::VanillaRecipes::for_kind(kind);
                        for (slot, stack) in loaded.items.iter().enumerate().take(3) {
                            f.set_item(slot, stack.clone(), &recipes);
                        }
                    }
                    if let Some(f) = world.furnace(pos).cloned() {
                        beichen_world::furnace::persist(world, pos, &f, &block_id);
                    }
                }
                Kind::Brewing => {
                    let world = &mut server.level_mut(level).world;
                    if let Some(b) = world.brewing_stand_mut(pos) {
                        for (i, s) in loaded.items.iter().enumerate().take(5) {
                            b.items[i] = s.clone();
                        }
                    }
                    if let Some(b) = world.brewing_stand(pos).cloned() {
                        beichen_world::brewing::persist(world, pos, &b);
                    }
                }
                Kind::Plain | Kind::Shulker => write_plain(server, level, pos, &loaded.items),
            }
        }
        Place::Pair(a, b) => {
            write_plain(server, level, a, &loaded.items[..27]);
            write_plain(server, level, b, &loaded.items[27..]);
        }
    }
    // A composter changes through `setBlock` (flags 3), which already updates its neighbours.
    if matches!(loaded.kind, Kind::ComposterIn | Kind::ComposterOut) {
        return;
    }
    let cells: [Option<BlockPos>; 2] = match loaded.place {
        Place::Block(p) => [Some(p), None],
        Place::Pair(a, b) => [Some(a), Some(b)],
        Place::Cart(_) => [None, None],
    };
    for cell in cells.into_iter().flatten() {
        beichen_world::behavior::block_entity_changed(&mut server.level_ctx(level), cell);
    }
}

/// Write a plain block-entity container's `Items`, keeping the rest of its compound.
pub fn write_plain(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, items: &[ItemStack]) {
    let mut be = server.level(level).world.block_entity(pos).cloned().unwrap_or_default();
    be.insert("Items", Tag::List(items_to_be(items)));
    server.level_mut(level).world.set_block_entity(pos, be);
}

/// `Container.getMaxStackSize(stack)` (`Container`): the container's own cap under the
/// item's own max. The composter's input (`ComposterBlock.InputContainer.getMaxStackSize`,
/// `ComposterBlock`), chiseled bookshelf (`ChiseledBookShelfBlockEntity.getMaxStackSize`,
/// ), and jukebox (`JukeboxBlockEntity.getMaxStackSize`) each hold ONE item per
/// slot; every other container the port models caps at the item's max stack size. Vanilla uses this in
/// `HopperBlockEntity.tryMoveInItem` (`:…`) and in `CrafterBlock.dispenseItem`'s one-item-at-a-time
/// test (`CrafterBlock`).
fn slot_max_stack_size(kind: Kind, stack: &ItemStack) -> i32 {
    match kind {
        Kind::ComposterIn | Kind::Bookshelf | Kind::Jukebox => 1,
        _ => stack_max_stack_size(stack),
    }
}

/// `HopperBlockEntity.addItem(from, container, stack, face)` for one item (`HopperBlockEntity:
/// 262-283`) into the container at `target`, through the side `face` of that container. `None` when no
/// container is at `target` (`getContainerAt`); `Some(placed)` otherwise.
pub fn insert_into_container(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    target: BlockPos,
    face: u8,
    one: &ItemStack,
) -> Option<bool> {
    let mut loaded = container_at(server, level, target)?;
    if loaded_lock_transfers(server, level, &loaded) {
        return Some(false);
    }
    let placed = put_one(&mut loaded, one, Some(face));
    if placed {
        store(server, level, &loaded);
    }
    Some(placed)
}

/// `HopperBlockEntity.addItem(from, container, stack, face)` (`HopperBlockEntity:
/// 262-283`) over a whole stack: one pass over the container's face slots, filling each
/// empty or matching slot up to its stack limit, exactly as `tryMoveInItem` does per slot.
/// One container read/write for the whole stack, as vanilla's one `addItem` call does.
pub fn insert_stack_into_container(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    target: BlockPos,
    face: u8,
    stack: &ItemStack,
) -> Option<ItemStack> {
    let mut loaded = container_at(server, level, target)?;
    if loaded_lock_transfers(server, level, &loaded) {
        return Some(stack.clone());
    }
    let mut rest = stack.clone();
    // `HopperBlockEntity.tryMoveInItem` (`:…`): `min(container.getMaxStackSize(stack), stack.getMaxStackSize())`.
    let max = slot_max_stack_size(loaded.kind, stack);
    for slot in face_slots(loaded.kind, loaded.items.len(), face) {
        if rest.is_empty() {
            break;
        }
        if !can_place_slot(loaded.kind, &loaded.items, slot, &rest) {
            continue;
        }
        let current = &mut loaded.items[slot];
        if current.is_empty() {
            let take = rest.count.min(max);
            *current = ItemStack { count: take, ..rest.clone() };
            rest.count -= take;
        } else if same_stack(current, &rest) && current.count < max {
            let take = rest.count.min(max - current.count);
            current.count += take;
            rest.count -= take;
        }
        if rest.count <= 0 {
            rest = empty_stack();
        }
    }
    store(server, level, &loaded);
    Some(rest)
}

/// `HopperBlockEntity.isFullContainer` (`:…`): every face slot holds a full stack.
fn is_full(loaded: &Loaded, face: u8) -> bool {
    face_slots(loaded.kind, loaded.items.len(), face)
        .all(|s| loaded.items[s].count >= slot_max_stack_size(loaded.kind, &loaded.items[s]))
}

/// `HopperBlockEntity.tryMoveInItem` for one item into `loaded` through `face` (`None` = every slot,
/// the `addItem(from, container, stack, null)` form). Returns true when it was placed.
fn put_one(loaded: &mut Loaded, one: &ItemStack, face: Option<u8>) -> bool {
    let slots = match face {
        Some(f) => face_slots(loaded.kind, loaded.items.len(), f),
        None => FaceSlots::Range(0..loaded.items.len()),
    };
    let max = slot_max_stack_size(loaded.kind, one);
    for slot in slots {
        if !can_place_slot(loaded.kind, &loaded.items, slot, one) {
            continue;
        }
        let current = &mut loaded.items[slot];
        if current.is_empty() {
            *current = ItemStack { count: 1, ..one.clone() };
            return true;
        }
        if same_stack(current, one) && current.count < max {
            current.count += 1;
            return true;
        }
    }
    false
}

/// Insert a single item into a plain slice (e.g. a hopper inventory) in-place,
/// avoiding `Loaded` allocation and avoiding `ItemStack::clone` when merging into
/// an existing partial stack.
#[inline]
fn put_one_plain(dst: &mut [ItemStack], stack: &ItemStack) -> bool {
    let max = stack_max_stack_size(stack);
    for current in dst.iter_mut() {
        if current.is_empty() {
            *current = ItemStack { count: 1, ..stack.clone() };
            return true;
        }
        if same_stack(current, stack) && current.count < max {
            current.count += 1;
            return true;
        }
    }
    false
}

/// Single-pass insertion of up to `stack.count` items into a plain container slice
/// (matching vanilla `HopperBlockEntity.addItem` / repeated `put_one` slot order)
/// without cloning the container or cloning `stack` per item. Returns remaining count.
fn put_stack_into_plain(dst: &mut [ItemStack], stack: &ItemStack) -> i32 {
    let mut left = stack.count;
    if left <= 0 {
        return 0;
    }
    let max = stack_max_stack_size(stack);
    for current in dst.iter_mut() {
        if left <= 0 {
            break;
        }
        if current.is_empty() {
            let take = left.min(max);
            *current = ItemStack { count: take, ..stack.clone() };
            left -= take;
        } else if same_stack(current, stack) && current.count < max {
            let take = left.min(max - current.count);
            current.count += take;
            left -= take;
        }
    }
    left
}

/// Mutate a hopper's `TransferCooldown` tag directly inside the chunk's BE table
/// without deep-cloning its `Items` compound, invalidating cached chunk packets,
/// or waking neighboring sleeping hoppers. Returns `false` if no BE exists yet.
fn set_cooldown_in_place(world: &mut beichen_world::state::World, pos: BlockPos, cooldown: i32) -> bool {
    let cp = mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4);
    let Some(lc) = world.chunk_mut(cp) else { return false };
    let Some((_, be)) = lc.chunk.block_entities.iter_mut().find(|(p, _)| *p == pos) else {
        return false;
    };
    be.insert("TransferCooldown", Tag::Int(cooldown));
    lc.chunk.set_dirty(true);
    true
}

/// `HopperBlockEntity.ejectItems`: every non-empty hopper slot is tried in slot order, one item each, into the
/// container the hopper faces, through the side opposite its facing; the first item that moves ends the eject.
/// A slot the container refuses (a reagent into a brewing stand's side) is skipped, not the whole eject.
fn eject(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    facing: u8,
    hopper: &mut [ItemStack],
    from_ticked: i64,
) -> bool {
    let (dx, dy, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let Some(mut loaded) = container_at(server, level, target) else { return false };
    if loaded_lock_transfers(server, level, &loaded) {
        return false;
    }
    let from_face = dir::opposite(facing);
    if is_full(&loaded, from_face) {
        return false;
    }
    // `tryMoveInItem`'s `wasEmpty` (`HopperBlockEntity`): the receive cooldown is
    // only for a hopper that was empty before the insert.
    let was_empty = loaded.items.iter().all(ItemStack::is_empty);
    for src in 0..hopper.len() {
        if hopper[src].is_empty() {
            continue;
        }
        if !put_one(&mut loaded, &hopper[src], Some(from_face)) {
            continue;
        }
        hopper[src].count -= 1;
        if hopper[src].count <= 0 {
            hopper[src] = empty_stack();
        }
        let target_was_sleeping = server.level(level).world.hopper_sleeping.contains(&target);
        store(server, level, &loaded);
        // `tryMoveInItem`: a hopper that was empty and receives from another
        // hopper starts a `8 - skipTickCount` cooldown.
        if was_empty && server.level(level).world.block_state(target).block().name() == "minecraft:hopper" {
            receive_cooldown(server, level, target, from_ticked, target_was_sleeping);
        }
        return true;
    }
    false
}

/// `HopperBlockEntity.tryMoveInItem` (`HopperBlockEntity`): the receiving
/// hopper's cooldown is `8 - skipTickCount`, where the skip is 1 when it already ticked at
/// or after the source hopper in the same tick (`tickedGameTime`). A custom
/// cooldown (> 8) is left alone (`isOnCustomCooldown`).
fn receive_cooldown(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    target: BlockPos,
    from_ticked: i64,
    was_sleeping: bool,
) {
    server.level_mut(level).world.wake_hopper(target);
    let target_ticked = server
        .level(level)
        .world
        .hopper_ticked_time
        .get(&target)
        .copied()
        .unwrap_or_else(|| {
            server
                .level(level)
                .world
                .block_entity(target)
                .and_then(|be| be.get_long(TICKED_GAME_TIME))
                .unwrap_or(0)
        });
    let existing_cd = match server.level(level).world.block_entity(target) {
        Some(be) => be.get_int("TransferCooldown").unwrap_or(-1),
        None => return,
    };
    if existing_cd > TRANSFER_COOLDOWN {
        return;
    }
    // A sleeping target was skipped earlier in this tick; waking it with skip=1
    // yields cooldown 7 at end-of-tick, matching vanilla's tick-order invariant.
    let skip = if was_sleeping || target_ticked >= from_ticked { 1 } else { 0 };
    let new_cd = TRANSFER_COOLDOWN - skip;
    if !set_cooldown_in_place(&mut server.level_mut(level).world, target, new_cd) {
        let Some(mut be) = server.level(level).world.block_entity(target).cloned() else { return };
        be.insert("TransferCooldown", Tag::Int(new_cd));
        server.level_mut(level).world.set_block_entity(target, be);
    }
    beichen_world::behavior::block_entity_changed(&mut server.level_ctx(level), target);
}

/// `InventoryPickupItemEvent` mask gate + veto for one ground item
/// (`HopperBlockEntity.suckInItems`): with no listener the check compiles to
/// one `EventMask` bit test and no allocation; with one it asks the mode and
/// the guests (R79 — this is the call site that holds the `Server`, so the
/// guest dispatch happens here rather than behind the `LevelCtx` hook).
fn suction_allowed(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, stack: &ItemStack) -> bool {
    if !server.listens(beichen_state::hooks::EventKind::HopperPickup) {
        return true;
    }
    let mode_allows =
        beichen_world::access::LevelAccess::hopper_pickup_allowed(&mut server.level_ctx(level), pos, stack);
    if !mode_allows {
        return false;
    }
    let mut game = server.take_game_slot();
    let allow = game.as_mut().is_none_or(|g| g.on_hopper_pickup_with_host(server.as_host_ops_mut(), pos, stack));
    let _ = server.swap_game_slot(game);
    allow
}

/// `HopperBlockEntity.suckInItems`: one item from the first takeable slot of the container above
/// (through the bottom face), else the item entities in the suck box.
fn suck(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, hopper: &mut [ItemStack]) -> bool {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if let Some(loaded) = container_at(server, level, above) {
        return suck_from_container(server, level, Place::Block(pos), loaded, hopper);
    }
    // `isBlocked`: a full collision block above the hopper, not one that lets hoppers through.
    let above_state = server.level(level).world.block_state(above);
    let blocked = above_state.physics().is_collision_shape_full_block && !above_state.block().is_in_tag("minecraft:does_not_block_hoppers");
    if blocked {
        return false;
    }
    suck_items_in_area(server, level, pos, suck_box(pos), hopper)
}

fn suck_from_container(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    _into_place: Place,
    mut loaded: Loaded,
    hopper: &mut [ItemStack],
) -> bool {
    if loaded_lock_transfers(server, level, &loaded) {
        return false;
    }
    for slot in face_slots(loaded.kind, loaded.items.len(), dir::DOWN) {
        let stack = &loaded.items[slot];
        if stack.is_empty() || !can_take_slot(loaded.kind, slot, stack, dir::DOWN) {
            continue;
        }
        if !put_one_plain(hopper, stack) {
            continue;
        }
        loaded.items[slot].count -= 1;
        if loaded.items[slot].count <= 0 {
            loaded.items[slot] = empty_stack();
        }
        store(server, level, &loaded);
        return true;
    }
    false
}

fn suck_items_in_area(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    event_pos: BlockPos,
    area: Aabb,
    hopper: &mut [ItemStack],
) -> bool {
    if server.level(level).entities.item_eids().is_empty() {
        return false;
    }
    // Spatial-grid query over `area` instead of O(all items in level) linear scan.
    let nearby = server.level_mut(level).entities.nearby_entity_eids_in_order(area);
    let mut candidates: Vec<i32> = Vec::new();
    {
        let entities = &server.level(level).entities;
        for eid in nearby {
            if let Some(e) = entities.get(eid)
                && !e.removed
                && matches!(e.data, beichen_player::entity::store::EntData::Item { .. })
                && crate::piston_entities::store_box(e).intersects(&area)
            {
                candidates.push(eid);
            }
        }
    }
    if candidates.is_empty() {
        return false;
    }
    for eid in candidates {
        let Some(stack) = server.level(level).entities.get(eid).and_then(|e| match &e.data {
            beichen_player::entity::store::EntData::Item { stack, .. } => Some(stack.clone()),
            _ => None,
        }) else {
            continue;
        };
        // `InventoryPickupItemEvent` (CraftBukkit patch on
        // `HopperBlockEntity.suckInItems`): a cancelled pull leaves the item
        // entity untouched (`BarebonesScen`, S074).
        if !suction_allowed(server, level, event_pos, &stack) {
            continue;
        }
        let left = put_stack_into_plain(hopper, &stack);
        if left == stack.count {
            continue;
        }
        if left == 0 {
            crate::entities::remove_entity(server, eid);
        } else if let Some(e) = server.level_mut(level).entities.get_mut(eid) {
            if let beichen_player::entity::store::EntData::Item { stack, .. } = &mut e.data {
                stack.count = left;
            }
        }
        return true;
    }
    false
}

/// `MinecartHopper.suckInItems` (`MinecartHopper`): when enabled,
/// pulls 1 item from any container directly above `(x, y+0.5, z)` or picks up
/// item entities in the hopper suck box (if unblocked) or `cart_box.inflate(0.25, 0, 0.25)`.
pub fn suck_minecart(server: &mut beichen_state::ServerState, eid: i32) {
    use beichen_player::entity::store::EntData;
    use beichen_player::entity::vehicle::MinecartKind;
    let Some((level, feet, cart_box, mut items)) = server.entity_of(eid).and_then(|e| {
        let EntData::Minecart(cart) = &e.data else { return None };
        if cart.kind != MinecartKind::Hopper || !cart.enabled {
            return None;
        }
        Some((
            e.level,
            e.feet_pos(),
            crate::vehicle::entity_aabb_of(e.kind, e.pos),
            cart.items.clone(),
        ))
    }) else {
        return;
    };
    let pos = BlockPos::new(feet.x.floor() as i32, (feet.y + 0.5).floor() as i32, feet.z.floor() as i32);
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let mut moved = false;
    if let Some(loaded) = container_at(server, level, above) {
        moved = suck_from_container(server, level, Place::Cart(eid), loaded, &mut items);
    } else {
        let above_state = server.level(level).world.block_state(above);
        let blocked = above_state.physics().is_collision_shape_full_block
            && !above_state.block().is_in_tag("minecraft:does_not_block_hoppers");
        if !blocked {
            moved = suck_items_in_area(server, level, pos, suck_box(pos), &mut items);
        }
    }
    if !moved {
        let inflated = Aabb::new(
            cart_box.min_x - 0.25,
            cart_box.min_y,
            cart_box.min_z - 0.25,
            cart_box.max_x + 0.25,
            cart_box.max_y,
            cart_box.max_z + 0.25,
        );
        moved = suck_items_in_area(server, level, pos, inflated, &mut items);
    }
    if moved {
        store(server, level, &Loaded { place: Place::Cart(eid), kind: Kind::Plain, items });
    }
}

/// `HopperBlockEntity.entityInside` (`HopperBlockEntity`): an item entity
/// whose box intersects the hopper's suck box is pulled in through `tryMoveItems`
///  with `addItem(hopper, entity)`. `aabb` is the entity's
/// world-space box; `suck_box` is the same `Hopper.SUCK_AABB` cell column in world space.
pub fn entity_inside(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, eid: i32, aabb: &Aabb) {
    let state = server.level(level).world.block_state(pos);
    if state.block().name() != "minecraft:hopper" {
        return;
    }
    if !may_tick(server, level, pos) {
        return;
    }
    if !aabb.intersects(&suck_box(pos)) {
        return;
    }
    let Some(stack) = server.level(level).entities.get(eid).and_then(|e| match &e.data {
        beichen_player::entity::store::EntData::Item { stack, .. } => Some(stack.clone()),
        _ => None,
    }) else {
        return;
    };
    if stack.is_empty() || !suction_allowed(server, level, pos, &stack) {
        return;
    }
    let be = server.level(level).world.block_entity(pos).cloned().unwrap_or_default();
    // `tryMoveItems` (`HopperBlockEntity`) is called straight from `entityInside`, so
    // it never decrements the cooldown (`pushItemsTick`, owns that) — it only refuses
    // while one is running.
    let cooldown = be.get_int("TransferCooldown").unwrap_or(-1);
    if cooldown > 0 {
        return;
    }
    let mut items = items_from_be(&be, HOPPER_SIZE);
    // `tryMoveItems`: enabled, and not inventory-full.
    if prop(state, "enabled") == Some("false")
        || items.iter().all(|s| !s.is_empty() && s.count == stack_max_stack_size(s))
    {
        return;
    }
    let left = put_stack_into_plain(&mut items, &stack);
    if left == stack.count {
        return;
    }
    if left == 0 {
        crate::entities::remove_entity(server, eid);
    } else if let Some(e) = server.level_mut(level).entities.get_mut(eid) {
        if let beichen_player::entity::store::EntData::Item { stack, .. } = &mut e.data {
            stack.count = left;
        }
    }
    let mut be = be;
    be.insert("TransferCooldown", Tag::Int(TRANSFER_COOLDOWN));
    be.insert("Items", Tag::List(items_to_be(&items)));
    server.level_mut(level).world.wake_hopper(pos);
    server.level_mut(level).world.set_block_entity(pos, be);
    beichen_world::behavior::block_entity_changed(&mut server.level_ctx(level), pos);
}

/// `pushItemsTick` + `tryMoveItems` for the hopper at `pos`.
fn tick_hopper(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let state: BlockState = server.level(level).world.block_state(pos);
    if state.block().name() != "minecraft:hopper" {
        return;
    }
    let game_time = server.level(level).world_ticks.game_time();
    server.level_mut(level).world.hopper_ticked_time.insert(pos, game_time);
    let old_cooldown = server
        .level(level)
        .world
        .block_entity(pos)
        .and_then(|be| be.get_int("TransferCooldown"))
        .unwrap_or(0);
    let mut cooldown = (old_cooldown - 1).max(0);
    let mut changed = false;
    let mut items_modified = false;
    let mut updated_items: Option<Vec<ItemStack>> = None;

    if cooldown <= 0 {
        cooldown = 0;
        // `tryMoveItems`: only while enabled (`HopperBlock.ENABLED`, set from the redstone signal).
        if prop(state, "enabled") != Some("false") {
            let mut items = server
                .level(level)
                .world
                .block_entity(pos)
                .map_or_else(|| vec![empty_stack(); HOPPER_SIZE], |be| items_from_be(be, HOPPER_SIZE));
            let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::DOWN);
            if items.iter().any(|s| !s.is_empty()) {
                changed = eject(server, level, pos, facing, &mut items, game_time);
            }
            let full = items.iter().all(|s| !s.is_empty() && s.count == stack_max_stack_size(s));
            if !full {
                changed |= suck(server, level, pos, &mut items);
            }
            if changed {
                cooldown = TRANSFER_COOLDOWN;
                items_modified = true;
                updated_items = Some(items);
            }
        }
    }

    if items_modified {
        let mut be = server.level(level).world.block_entity(pos).cloned().unwrap_or_default();
        be.insert("TransferCooldown", Tag::Int(cooldown));
        if let Some(items) = updated_items {
            be.insert("Items", Tag::List(items_to_be(&items)));
        }
        server.level_mut(level).world.set_block_entity(pos, be);
        beichen_world::behavior::block_entity_changed(&mut server.level_ctx(level), pos);
    } else if cooldown != old_cooldown {
        if !set_cooldown_in_place(&mut server.level_mut(level).world, pos, cooldown) {
            let mut be = server.level(level).world.block_entity(pos).cloned().unwrap_or_default();
            be.insert("TransferCooldown", Tag::Int(cooldown));
            server.level_mut(level).world.set_block_entity(pos, be);
        }
    }

    // Put completely idle hoppers (cooldown 0, no transfer) to sleep until an adjacent
    // block/BE/container write or a nearby item/container-minecart wakes them.
    if !changed && cooldown == 0 {
        server.level_mut(level).world.sleep_hopper(pos);
    }
}

/// Wake any sleeping hoppers whose pickup box or adjacent container cell could
/// overlap a live ground item or container minecart.
/// Indexed by `hopper_sleeping_chunks` so items/carts in chunks with zero sleeping
/// hoppers do O(1) work with zero heap allocation.
fn wake_hoppers_for_entities(server: &mut beichen_state::ServerState, level: LevelId) {
    if server.level(level).world.hopper_sleeping_chunks.is_empty() {
        return;
    }
    let has_items = !server.level(level).entities.item_eids().is_empty();
    let has_carts = !server.level(level).entities.container_cart_eids().is_empty();
    if !has_items && !has_carts {
        return;
    }
    let lvl = server.level_mut(level);
    let entities = &lvl.entities;
    let world = &mut lvl.world;
    if has_items {
        for &eid in entities.item_eids() {
            if let Some(e) = entities.get(eid)
                && !e.removed
            {
                let bx = e.pos.x.floor() as i32;
                let by = e.pos.y.floor() as i32;
                let bz = e.pos.z.floor() as i32;
                let min_cx = (bx - 1) >> 4;
                let max_cx = (bx + 1) >> 4;
                let min_cz = (bz - 1) >> 4;
                let max_cz = (bz + 1) >> 4;
                let mut any_chunk = false;
                'chk: for cx in min_cx..=max_cx {
                    for cz in min_cz..=max_cz {
                        if world.hopper_sleeping_chunks.contains_key(&mc_data::math::ChunkPos::new(cx, cz)) {
                            any_chunk = true;
                            break 'chk;
                        }
                    }
                }
                if !any_chunk {
                    continue;
                }
                for dx in -1..=1 {
                    for dz in -1..=1 {
                        for dy in -2..=0 {
                            world.wake_hopper(BlockPos::new(bx + dx, by + dy, bz + dz));
                        }
                    }
                }
            }
        }
    }
    if has_carts && !world.hopper_sleeping_chunks.is_empty() {
        for &eid in entities.container_cart_eids() {
            if let Some(e) = entities.get(eid)
                && !e.removed
            {
                let bx = e.pos.x.floor() as i32;
                let by = e.pos.y.floor() as i32;
                let bz = e.pos.z.floor() as i32;
                let min_cx = (bx - 1) >> 4;
                let max_cx = (bx + 1) >> 4;
                let min_cz = (bz - 1) >> 4;
                let max_cz = (bz + 1) >> 4;
                let mut any_chunk = false;
                'chk_c: for cx in min_cx..=max_cx {
                    for cz in min_cz..=max_cz {
                        if world.hopper_sleeping_chunks.contains_key(&mc_data::math::ChunkPos::new(cx, cz)) {
                            any_chunk = true;
                            break 'chk_c;
                        }
                    }
                }
                if !any_chunk {
                    continue;
                }
                for dx in -1..=1 {
                    for dz in -1..=1 {
                        for dy in -2..=1 {
                            world.wake_hopper(BlockPos::new(bx + dx, by + dy, bz + dz));
                        }
                    }
                }
            }
        }
    }
}

/// The `BLOCK_ENTITIES` phase: every loaded hopper in a ticking chunk inside block-ticking range
/// (`Level.tickBlockEntities`, `Level`).
pub fn tick(server: &mut beichen_state::ServerState) {
    thread_local! {
        static HOPPER_SCRATCH: std::cell::RefCell<Vec<BlockPos>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let mut hoppers = HOPPER_SCRATCH.with(|b| std::mem::take(&mut *b.borrow_mut()));
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        if !server.worlds().levels[i].entities_tick() || server.worlds().levels[i].world.hoppers.is_empty() {
            continue;
        }
        wake_hoppers_for_entities(server, id);
        hoppers.clear();
        {
            let world = &server.level(id).world;
            if world.hopper_sleeping.len() == world.hoppers.len() {
                continue;
            }
            hoppers.extend(
                world
                    .hoppers
                    .iter()
                    .copied()
                    .filter(|p| {
                        !world.hopper_sleeping.contains(p)
                            && world.should_tick_block_entity_at(*p)
                            && world.block_state(*p).block().name() == "minecraft:hopper"
                    }),
            );
        }
        for &pos in &hoppers {
            tick_hopper(server, id, pos);
        }
    }
    hoppers.clear();
    HOPPER_SCRATCH.with(|b| *b.borrow_mut() = hoppers);
}

/// A fresh hopper block entity (five empty slots, no cooldown); `HopperBlock.newBlockEntity`.
pub fn empty_block_entity(pos: BlockPos) -> Compound {
    let mut be = Compound::new();
    be.insert("id", Tag::String("minecraft:hopper".into()));
    be.insert("x", Tag::Int(pos.x));
    be.insert("y", Tag::Int(pos.y));
    be.insert("z", Tag::Int(pos.z));
    be.insert("Items", Tag::List(items_to_be(&vec![empty_stack(); HOPPER_SIZE])));
    be
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(name: &str, count: i32) -> ItemStack {
        ItemStack {
            item: mc_data::item::Item::from_name(name).expect("item"),
            count,
            patch: Default::default(),
        }
    }

    #[test]
    fn lock_transfers_byte_tag_gates_only_when_set_nonzero() {
        assert!(!be_lock_transfers(None));
        let mut be = Compound::new();
        assert!(
            !be_lock_transfers(Some(&be)),
            "absent tag: vanilla transfer"
        );
        be.insert(LOCK_TRANSFERS_TAG, Tag::Byte(0));
        assert!(!be_lock_transfers(Some(&be)), "byte 0 clears the lock");
        be.insert(LOCK_TRANSFERS_TAG, Tag::Byte(1));
        assert!(be_lock_transfers(Some(&be)), "byte 1 locks transfers");
        be.insert(
            LOCK_TRANSFERS_TAG,
            Tag::String("beichen:lock_transfers".into()),
        );
        assert!(
            !be_lock_transfers(Some(&be)),
            "a non-byte tag is not the lock"
        );
    }

    #[test]
    fn bookshelf_and_jukebox_slot_max_stack_size_is_one() {
        let book = stack("minecraft:written_book", 2);
        let disc = stack("minecraft:music_disc_13", 2);
        assert_eq!(slot_max_stack_size(Kind::Bookshelf, &book), 1);
        assert_eq!(slot_max_stack_size(Kind::Jukebox, &disc), 1);
        assert_eq!(slot_max_stack_size(Kind::ComposterIn, &book), 1);
        assert_eq!(slot_max_stack_size(Kind::Plain, &book), 16);
    }

    #[test]
    fn bookshelf_put_one_caps_at_one_per_slot() {
        let mut loaded = Loaded {
            place: Place::Block(BlockPos::new(0, 64, 0)),
            kind: Kind::Bookshelf,
            items: vec![empty_stack(); 6],
        };
        let book = stack("minecraft:written_book", 1);
        assert!(put_one(&mut loaded, &book, Some(dir::UP)));
        assert_eq!(loaded.items[0].count, 1);
        assert!(put_one(&mut loaded, &book, Some(dir::UP)));
        assert_eq!(loaded.items[0].count, 1);
        assert_eq!(loaded.items[1].count, 1);
    }

    #[test]
    fn put_stack_into_plain_matches_repeated_put_one() {
        let initial = vec![
            stack("minecraft:stone", 60),
            stack("minecraft:dirt", 64),
            empty_stack(),
            stack("minecraft:stone", 63),
            stack("minecraft:oak_log", 64),
        ];
        let incoming = stack("minecraft:stone", 70);

        let mut fast = initial.clone();
        let rem_fast = put_stack_into_plain(&mut fast, &incoming);

        let mut slow = Loaded { place: Place::Block(BlockPos::new(0, 64, 0)), kind: Kind::Plain, items: initial };
        let mut rem_slow = incoming.count;
        while rem_slow > 0 && put_one(&mut slow, &ItemStack { count: 1, ..incoming.clone() }, None) {
            rem_slow -= 1;
        }

        assert_eq!(rem_fast, rem_slow);
        assert_eq!(fast, slow.items);
        assert_eq!(rem_fast, 1);
    }

    #[test]
    fn shulker_kind_refuses_shulker_box_nesting_and_allows_plain_items() {
        let items = vec![empty_stack(); 27];
        let shulker = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:red_shulker_box").unwrap(),
            count: 1,
            patch: Default::default(),
        };
        let plain_shulker = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:shulker_box").unwrap(),
            count: 1,
            patch: Default::default(),
        };
        let diamond = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:diamond").unwrap(),
            count: 1,
            patch: Default::default(),
        };
        assert!(!can_place_slot(Kind::Shulker, &items, 0, &shulker));
        assert!(!can_place_slot(Kind::Shulker, &items, 0, &plain_shulker));
        assert!(can_place_slot(Kind::Shulker, &items, 0, &diamond));
        assert!(can_place_slot(Kind::Plain, &items, 0, &shulker));
    }
}
