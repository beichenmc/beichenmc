//! `/loot` through the server (`LootCommand`): every source
//! (`fish`, `loot`, `kill`, `mine`) under the target forms (`give`,
//! `spawn`, `insert`, `replace block`, `replace entity`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const ALEX: &str = "LootAlex";

fn at(x: i32, y: i32, z: i32) -> BlockPos {
    BlockPos::new(x, y, z)
}

/// The item stacks a chest/barrel at `pos` holds, server-side.
fn chest_items(srv: &TestServer, pos: BlockPos) -> Vec<mc_protocol::item::ItemStack> {
    let be = srv
        .server
        .overworld()
        .world
        .block_entity(pos)
        .unwrap_or_else(|| panic!("no block entity at {pos:?}"))
        .clone();
    beichen_world::items_nbt::items_from_be(&be, 27)
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

#[test]
fn give_rolls_a_chest_table_into_the_inventory() {
    let (mut srv, _c) = boot();
    let before: i32 = srv.player(ALEX).inventory.slots.iter().filter_map(|s| s.0.as_ref()).map(|s| s.count).sum();
    // `loot` source (`dropChestLoot`): the reply names no table
    // (`LootCommand.drop` uses the plain callback).
    let out = srv.cmd("loot give LootAlex loot minecraft:chests/simple_dungeon");
    assert!(out.contains("Dropped"), "{out}");
    assert!(!out.contains("from loot table"), "{out}");
    let after: i32 = srv.player(ALEX).inventory.slots.iter().filter_map(|s| s.0.as_ref()).map(|s| s.count).sum();
    assert!(after > before, "inventory {before} -> {after}: {out}");
}

#[test]
fn a_bare_table_name_is_not_prefixed_with_a_layer() {
    let (mut srv, _c) = boot();
    // `Identifier.parse("simple_dungeon")` is `minecraft:simple_dungeon`
    // (ResourceOrIdArgument): no `chests/` guess.
    let out = srv.cmd("loot give LootAlex loot simple_dungeon");
    assert!(out.contains("Can't find element 'minecraft:simple_dungeon' in registry 'minecraft:loot_table'"), "{out}");
}

#[test]
fn mine_stone_spawns_cobblestone_at_the_target_position() {
    let (mut srv, _c) = boot();
    // Stone at y=200 drops cobblestone with no silk touch: `survives_explosion`
    // passes (no explosion radius), and the bare hand is no harvest gate here.
    let out = srv.cmd("loot spawn 0 202 0 mine 0 200 0");
    assert!(out.contains("from loot table minecraft:blocks/stone"), "{out}");
    let drops = srv.item_entities();
    let near: Vec<_> = drops
        .iter()
        .filter(|(_, p)| (p.x - 0.5).abs() < 1.0 && (p.z - 0.5).abs() < 1.0 && (p.y - 202.0).abs() < 1.5)
        .collect();
    assert!(!near.is_empty(), "no drop near (0.5, 202, 0.5): {drops:?}");
}

#[test]
fn mine_with_a_silk_touch_pickaxe_drops_the_stone_itself() {
    let (mut srv, _c) = boot();
    // The tool is a loot parameter (`match_tool`), not a harvest gate.
    let out = srv.cmd("loot give LootAlex mine 0 200 0 minecraft:diamond_pickaxe[enchantments={silk_touch:1}]");
    assert!(out.contains("from loot table minecraft:blocks/stone"), "{out}");
    assert!(out.contains("minecraft:stone") || out.contains("[Stone]") || out.contains("Stone"), "{out}");
}

#[test]
fn insert_and_replace_block_fill_a_chest() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 201 0 minecraft:chest");

    let out = srv.cmd("loot insert 0 201 0 mine 0 200 0");
    assert!(out.contains("Dropped 1 "), "{out}");
    let items = chest_items(&srv, at(0, 201, 0));
    assert!(items.iter().any(|s| s.count > 0 && s.item.name() == "minecraft:cobblestone"), "{items:?}");

    // `replace block <pos> <slot> <count>` writes the slot range (blockReplace):
    // one stack dropped, so the second slot takes `ItemStack.EMPTY`, and the
    // reply still counts both accepted writes.
    let out = srv.cmd("loot replace block 0 201 0 container.5 2 mine 0 200 0");
    assert!(out.contains("Dropped 2 "), "{out}");
    let items = chest_items(&srv, at(0, 201, 0));
    assert!(items[5].count > 0, "{:?}", &items[4..8]);
    assert_eq!(items[6].count, 0, "{:?}", &items[4..8]);
}

#[test]
fn replace_block_refuses_a_slot_outside_the_container() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 201 0 minecraft:chest");
    let out = srv.cmd("loot replace block 0 201 0 container.40 mine 0 200 0");
    assert!(out.contains("does not have slot"), "{out}");
}

#[test]
fn insert_into_a_non_container_is_refused() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("loot insert 0 201 0 mine 0 200 0");
    assert!(out.contains("is not a container"), "{out}");
}

#[test]
fn replace_entity_huge_count_stops_at_the_entitys_real_slots() {
    let (mut srv, _c) = boot();
    // `setSlots` walks `0..count` (`LootCommand`); only the entity's real slot ids answer, so the
    // command must finish at the slot-id boundary instead of spinning through `i32::MAX` null lookups.
    let out = srv.cmd("loot replace entity LootAlex hotbar.0 2147483647 mine 0 200 0");
    assert!(out.contains("Dropped 74 items"), "only the player's 74 addressable slots are visited, not 2^31: {out}");
    let total: i32 = srv.player(ALEX).inventory.slots.iter().filter_map(|s| s.0.as_ref()).map(|s| s.count).sum();
    // Slot 0 gets the drop; the later mainhand slot (98) aliases the selected hotbar slot and takes the empty
    // stack the remaining range writes (`SLOT_RANGES` order), exactly as the same command without a count does.
    assert_eq!(total, 0, "the trailing empty writes cover every later valid slot");
}

#[test]
fn replace_entity_writes_the_players_hotbar() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("loot replace entity LootAlex hotbar.0 mine 0 200 0");
    assert!(out.contains("from loot table minecraft:blocks/stone"), "{out}");
    let slot = srv.find_slot(ALEX, "cobblestone").expect("cobblestone in hotbar 0");
    assert_eq!(slot, 36, "hotbar 0 is flat slot 36");
}

#[test]
fn mining_air_names_the_missing_loot_table() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("loot give LootAlex mine 0 205 0");
    assert!(out.contains("has no loot table"), "{out}");
}

#[test]
fn kill_rolls_the_victims_own_table_and_names_it() {
    let (mut srv, _c) = boot();
    srv.cmd("summon zombie 3 201 3 {}");
    let out = srv.cmd("loot give LootAlex kill @e[type=zombie,limit=1]");
    assert!(out.contains("from loot table minecraft:entities/zombie"), "{out}");
}

#[test]
fn a_fish_roll_names_no_table_in_the_reply() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("loot give LootAlex fish minecraft:gameplay/fishing 0 200 0 minecraft:fishing_rod");
    assert!(!out.contains("from loot table"), "{out}");
    assert!(out.contains("Dropped"), "{out}");
}

/// The three live slots of a shelf at `pos`.
fn shelf_items(srv: &TestServer, pos: BlockPos) -> Vec<mc_protocol::item::ItemStack> {
    use beichen_world::list_container::ListBackedContainer as _;
    srv.server.overworld().world.shelf_entity(pos).expect("the shelf").items().clone()
}

/// `LootCommand.blockReplace` asks `Container.canPlaceItem` before `setItem`
/// (`LootCommand`). A shelf answers through `ListBackedContainer.canPlaceItem`
/// (`ListBackedContainer`): an empty slot, or one holding fewer than
/// `getMaxStackSize(stack)` items. A full slot therefore refuses the drop and a partly filled one is
/// replaced.
#[test]
fn replace_block_respects_a_shelfs_can_place_item() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 3 201 3 minecraft:oak_shelf");
    srv.cmd("item replace block 3 201 3 container.1 with minecraft:apple 64");
    let out = srv.cmd("loot replace block 3 201 3 container.1 loot minecraft:blocks/emerald_ore");
    assert!(!out.contains("Dropped 1 "), "a full shelf slot refuses the drop: {out}");
    let items = shelf_items(&srv, at(3, 201, 3));
    assert_eq!((items[1].item.name(), items[1].count), ("minecraft:apple", 64), "{items:?}");

    // Ten apples are below the 64 cap, so the slot takes the emerald and `setItem` replaces its stack.
    srv.cmd("item replace block 3 201 3 container.2 with minecraft:apple 10");
    let out = srv.cmd("loot replace block 3 201 3 container.2 loot minecraft:blocks/emerald_ore");
    assert!(out.contains("Dropped 1 "), "{out}");
    let items = shelf_items(&srv, at(3, 201, 3));
    assert_eq!((items[2].item.name(), items[2].count), ("minecraft:emerald", 1), "{items:?}");
}

/// `LootCommand.blockReplace`/`distributeToContainer` set only the slots they take
/// (`LootCommand`), so a slot outside the replaced range is never rewritten. A chiseled
/// bookshelf makes the difference visible: `setItem` moves `last_interacted_slot`
/// (`ChiseledBookShelfBlockEntity`), which the comparator reads
/// (`ChiseledBookShelfBlock.getAnalogOutputSignal`).
#[test]
fn replace_block_does_not_rewrite_unselected_bookshelf_slots() {
    let (mut srv, _c) = boot();
    let pos = at(3, 201, 3);
    srv.cmd("setblock 3 201 3 minecraft:chiseled_bookshelf[facing=north]");
    srv.cmd("item replace block 3 201 3 container.4 with minecraft:book");
    let last = |srv: &TestServer| {
        srv.server.overworld().world.chiseled_bookshelf(pos).map_or(-1, |b| b.last_interacted_slot())
    };
    assert_eq!(last(&srv), 4, "the first book went into slot 4");

    // One slot selected: `minecraft:blocks/bookshelf` drops three books, and only `container.0` is written,
    // so the last-touched slot is 0 — not the untouched slot 4.
    let out = srv.cmd("loot replace block 3 201 3 container.0 1 loot minecraft:blocks/bookshelf");
    assert!(out.contains("Dropped 3 "), "{out}");
    assert_eq!(last(&srv), 0, "only the replaced slot is set: {out}");
    let books = srv.server.overworld().world.chiseled_bookshelf(pos).expect("the shelf").slot_items().to_vec();
    assert_eq!((books[0].item.name(), books[0].count), ("minecraft:book", 3), "{books:?}");
    assert_eq!((books[4].item.name(), books[4].count), ("minecraft:book", 1), "{books:?}");
}

/// `LootCommand.blockDistribute` grows the merged stacks in place and calls `container.setChanged()`
/// once per accepted drop (`LootCommand`), so a drop that spills over two shelf slots
/// sends one block-entity update and posts one `BLOCK_ACTIVATE` — not one per grown slot.
#[test]
fn insert_merging_two_slots_notifies_once() {
    let (mut srv, mut c) = boot();
    let pos = at(3, 201, 3);
    srv.cmd("setblock 3 201 3 minecraft:oak_shelf");
    srv.cmd("item replace block 3 201 3 container.0 with minecraft:book 62");
    srv.cmd("item replace block 3 201 3 container.1 with minecraft:book 62");
    srv.tick_n(2);
    c.barrier(&mut srv);
    c.clear_journal();

    // `minecraft:blocks/bookshelf` drops three books: two go into slot 0 (62 -> 64) and one into slot 1.
    let out = srv.cmd("loot insert 3 201 3 loot minecraft:blocks/bookshelf");
    assert!(out.contains("Dropped 3 "), "{out}");
    srv.tick_n(2);
    c.barrier(&mut srv);
    let packets = c.all::<wp::BlockEntityData>().into_iter().filter(|p| p.pos == pos).count();
    assert_eq!(packets, 1, "one setChanged per accepted drop, not one per merged slot");

    let items = shelf_items(&srv, pos);
    assert_eq!((items[0].item.name(), items[0].count), ("minecraft:book", 64), "{items:?}");
    assert_eq!((items[1].item.name(), items[1].count), ("minecraft:book", 63), "{items:?}");
}
