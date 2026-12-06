//! `/item replace` (ItemCommands) — entity slots (hotbar / armor /
//! ender chest), block containers and the `from` source reads.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "ItemA";

#[test]
fn replace_entity_slots_and_block_containers() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // `/item replace entity <p> hotbar.0 with minecraft:diamond 5` —
    // `hotbar.0` is vanilla items index 0 → flat 36 (`Inventory.items_slot`).
    let out = srv.cmd(&format!("item replace entity {N} hotbar.0 with minecraft:diamond 5"));
    // 26.3 `commands.item.entity.replace.success.single.known_item`:
    // "Replaced %s slot(s) on %s with %s" (`EntityItemAccessor`).
    assert!(out.contains("Replaced 1 slot(s) on ItemA with [Diamond]"), "out: {out}");
    let stack = srv.player(N).inventory.slots[36].0.clone().expect("hotbar.0 stack");
    assert_eq!(stack.item.name(), "minecraft:diamond");
    assert_eq!(stack.count, 5);
    c.until(&mut srv, "replaced stack in the mirror", 3000, |c| c.inv_count("diamond") == 5);
    assert_eq!(c.inv_count("diamond"), 5, "client mirror");

    // Default count = 1, and `armor.head` (id 103 → HEAD, flat 5).
    srv.cmd(&format!("item replace entity {N} armor.head with minecraft:golden_helmet"));
    let head = srv.player(N).inventory.slots[5].0.clone().expect("head stack");
    assert_eq!(head.item.name(), "minecraft:golden_helmet");
    assert_eq!(head.count, 1);

    // Non-HEAD armor slots validate `equippable.slot`
    // (`SlotAccess.forEquipmentSlot`), so a helmet is rejected in the chest
    // slot — `no_changed.known_item`, nothing written.
    let out = srv.cmd(&format!("item replace entity {N} armor.chest with minecraft:golden_helmet"));
    // 26.3 `commands.item.target.failed.known_item` (no per-slot variant any
    // more, `ItemCommands`).
    assert!(out.contains("No targets accepted item 1 minecraft:golden_helmet into specified slots"), "out: {out}");
    assert!(srv.player(N).inventory.slots[6].0.is_none(), "chest slot untouched");

    // Ender chest: `enderchest.N` → `EnderItems[N]` (id 200+N).
    let out = srv.cmd(&format!("item replace entity {N} enderchest.3 with minecraft:gold_ingot 7"));
    assert!(out.contains("Replaced 1 slot(s) on ItemA with [Gold Ingot]"), "out: {out}");
    let ender = srv.player(N).ender_items[3].0.clone().expect("ender slot 3");
    assert_eq!((ender.item.name(), ender.count), ("minecraft:gold_ingot", 7));
    // `minecraft:air` is an empty stack (`ItemStack.isEmpty`) → clears.
    let out = srv.cmd(&format!("item replace entity {N} enderchest.3 with minecraft:air"));
    assert!(out.contains("Replaced 1 slot(s) on ItemA with [Air]"), "out: {out}");
    assert!(srv.player(N).ender_items[3].0.is_none(), "ender slot 3 cleared");
    // `enderchest.27` is not a `SlotRanges` name (the range is 27 wide), so
    // `SlotSourceArgument.parse` falls through to the `slot_source` registry
    // (SlotSourceArgument) → `argument.resource_or_id.no_such_element`.
    let out = srv.cmd(&format!("item replace entity {N} enderchest.27 with minecraft:air"));
    assert!(out.contains("Can't find element 'minecraft:enderchest.27' in registry 'minecraft:slot_source'"), "out: {out}");

    // `from entity <p> <slot>` copy path; an inapplicable *source* slot
    // (armor.body has no backing slot here) is `commands.item.source.no_such_slot`
    // with the slot name (`SlotSourceArgument.Result.name()`, ItemCommands).
    srv.cmd(&format!("item replace entity {N} hotbar.3 with minecraft:emerald 2"));
    let out = srv.cmd(&format!("item replace entity {N} hotbar.2 from entity {N} hotbar.3"));
    // A `from` copy is not a known item: `replace.success.single` (no suffix).
    assert!(out.contains("Replaced 1 slot(s) on ItemA"), "out: {out}");
    let copied = srv.player(N).inventory.slots[38].0.clone().expect("hotbar.3 stack");
    assert_eq!((copied.item.name(), copied.count), ("minecraft:emerald", 2));
    let out = srv.cmd(&format!("item replace entity {N} hotbar.2 from entity {N} armor.body"));
    assert!(out.contains("The source does not have slot armor.body"), "out: {out}");

    // Block container: chest `container.0` (27-slot half).
    srv.cmd("setblock 5 202 5 minecraft:chest");
    let out = srv.cmd("item replace block 5 202 5 container.0 with minecraft:apple 3");
    assert!(out.contains("Replaced 1 slot(s) at 5, 202, 5 with [Apple]"), "out: {out}");
    // …and copy it into a player slot via `from block`.
    let out = srv.cmd(&format!("item replace entity {N} hotbar.1 from block 5 202 5 container.0"));
    assert!(out.contains("Replaced 1 slot(s) on ItemA"), "out: {out}");
    let copied = srv.player(N).inventory.slots[37].0.clone().expect("hotbar.1 stack");
    assert_eq!((copied.item.name(), copied.count), ("minecraft:apple", 3));
    // Out-of-range block slot → `no_such_slot`.
    let out = srv.cmd("item replace block 5 202 5 container.27 with minecraft:apple");
    assert!(out.contains("The target does not have slot container.27"), "out: {out}");
    // Non-container block → `not_a_container`.
    let out = srv.cmd("item replace block 5 202 6 container.0 with minecraft:apple");
    assert!(out.contains("Target position 5, 202, 6 is not a container"), "out: {out}");

    // Unknown slot name → same registry fallthrough (SlotSourceArgument).
    let out = srv.cmd(&format!("item replace entity {N} hotbar.9 with minecraft:air"));
    assert!(out.contains("Can't find element 'minecraft:hotbar.9' in registry 'minecraft:slot_source'"), "out: {out}");
    // Multi-slot range: 26.3 `SlotSourceArgument` reads `SlotRanges.tryRead` with
    // no single-slot check. `replace` takes `ItemProvider.of` (one item), so the
    // array collection stops after the first selected slot (SlotCollection).
    let out = srv.cmd(&format!("item replace entity {N} hotbar.* with minecraft:air"));
    assert!(out.contains("Replaced 1 slot(s) on ItemA with [Air]"), "out: {out}");
    assert!(srv.player(N).inventory.slots[36].0.is_none(), "first hotbar slot cleared");
    // `fill` cycles its provider (`ItemProvider.cycle`), so every selected slot is set.
    let out = srv.cmd(&format!("item fill entity {N} hotbar.* with minecraft:air"));
    assert!(out.contains("Replaced 9 slot(s) on ItemA with [Air]"), "out: {out}");
    assert!(srv.player(N).inventory.slots[36..45].iter().all(|s| s.0.is_none()), "hotbar cleared");

    // `overstacked` — count above the item's max stack size.
    let out = srv.cmd(&format!("item replace entity {N} hotbar.2 with minecraft:diamond_sword 5"));
    assert!(out.contains("minecraft:diamond_sword can only stack up to 1"), "out: {out}");
}

/// Wire tree: `/item` is `LEVEL_GAMEMASTERS` (ItemCommands) so it is
/// filtered for op<2 clients; for a gamemaster the `slots` argument must
/// declare `minecraft:slot_source` (`SlotSourceArgument`, registry id 57 per
/// `ArgumentTypeInfos`, ItemCommands/113) and `count` `integer(1, 99)`.
#[test]
fn item_tree_visible_only_to_gamemasters() {
    use mc_protocol::packets::play_clientbound_ui::{CommandArgument, CommandNodeStub, Commands};

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let plain = FakeClient::connect(&mut srv, "ItemB");
    let tree = plain.last::<Commands>().expect("ItemB join tree");
    assert!(
        !tree
            .entries
            .iter()
            .any(|n| matches!(&n.stub, CommandNodeStub::Literal { name } if name == "item")),
        "non-op tree must not declare /item"
    );

    let uuid = beichen_net::offline_uuid("ItemC");
    assert!(srv.server.core.ops.op(uuid, "ItemC", 4), "grant op");
    let op = FakeClient::connect(&mut srv, "ItemC");
    let tree = op.last::<Commands>().expect("ItemC join tree");
    assert!(
        tree.entries
            .iter()
            .any(|n| matches!(&n.stub, CommandNodeStub::Literal { name } if name == "item")),
        "gamemaster tree missing /item"
    );
    assert!(
        tree.entries.iter().any(|n| matches!(
            &n.stub,
            CommandNodeStub::Argument { name, properties: CommandArgument::Raw { id: 57, .. }, .. }
                if name == "slots"
        )),
        "slots argument is not minecraft:slot_source"
    );
    assert!(
        tree.entries.iter().any(|n| matches!(
            &n.stub,
            CommandNodeStub::Argument { name, properties: CommandArgument::Integer { min: Some(1), max: Some(99) }, .. }
                if name == "count"
        )),
        "count argument is not integer(1, 99)"
    );
}

/// Every block entity whose class implements `Container` in 26.3 accepts `/item … block`
/// (`BlockItemAccessor`:
/// `level.getBlockEntity(pos) instanceof Container`).
///
/// A copper chest's block entity is a `ChestBlockEntity`: `CopperChestBlock extends ChestBlock`
/// and passes `BlockEntityTypes.CHEST`
/// (`CopperChestBlock`), so every oxidation/waxed
/// state is a `Container`. The shelf and the chiseled bookshelf implement `ListBackedContainer`
/// (`ShelfBlockEntity`, `ChiseledBookShelfBlockEntity` →
/// `ListBackedContainer extends Container`), and the decorated pot and jukebox implement
/// `ContainerSingleItem.BlockContainerSingleItem` (`DecoratedPotBlockEntity`,
/// `JukeboxBlockEntity` → `ContainerSingleItem extends Container`).
/// A sign's and a campfire's block entity are not containers (`SignBlockEntity`;
/// `CampfireBlockEntity implements Clearable` only).
#[test]
fn replace_and_modify_block_accept_every_container_block_entity() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // Copper chests: a 27-slot `ChestBlockEntity` in all eight states.
    const COPPER: [&str; 8] = [
        "copper_chest",
        "exposed_copper_chest",
        "weathered_copper_chest",
        "oxidized_copper_chest",
        "waxed_copper_chest",
        "waxed_exposed_copper_chest",
        "waxed_weathered_copper_chest",
        "waxed_oxidized_copper_chest",
    ];
    for (i, name) in COPPER.iter().enumerate() {
        let x = -8 + i as i32;
        srv.cmd(&format!("setblock {x} 201 4 minecraft:{name}"));
        let out = srv.cmd(&format!("item replace block {x} 201 4 container.0 with minecraft:diamond 3"));
        assert!(out.contains(&format!("Replaced 1 slot(s) at {x}, 201, 4 with [Diamond]")), "{name}: {out}");
        let out = srv.cmd(&format!("execute if items block {x} 201 4 container.0 minecraft:diamond"));
        assert!(out.contains("Test passed. Count: 3"), "{name}: {out}");
        // `/item modify block` runs the same container access.
        let out = srv.cmd(&format!(
            r#"item modify block {x} 201 4 container.0 {{function:"minecraft:set_count",count:7}}"#
        ));
        assert!(out.contains(&format!("Modified 1 slot(s) at {x}, 201, 4")), "{name}: {out}");
        let out = srv.cmd(&format!("execute if items block {x} 201 4 container.0 minecraft:diamond"));
        assert!(out.contains("Test passed. Count: 7"), "{name}: {out}");
        // The chest BE compound carries the stack, so a later open sees it.
        let be = srv.server.overworld().world.block_entity(BlockPos::new(x, 201, 4)).cloned();
        let be = be.expect("copper chest BE compound");
        let items = beichen_world::items_nbt::items_from_be(&be, 27);
        assert_eq!(items[0].item.name(), "minecraft:diamond", "{name} slot 0");
        assert_eq!(items[0].count, 7, "{name} slot 0 count");
    }

    // Shelf (`ListBackedContainer`, three slots).
    srv.cmd("setblock 0 201 4 minecraft:oak_shelf");
    let out = srv.cmd("item replace block 0 201 4 container.1 with minecraft:apple 2");
    assert!(out.contains("Replaced 1 slot(s) at 0, 201, 4 with [Apple]"), "{out}");
    let out = srv.cmd("execute if items block 0 201 4 container.1 minecraft:apple");
    assert!(out.contains("Test passed. Count: 2"), "{out}");
    let out = srv.cmd("item replace block 0 201 4 container.3 with minecraft:apple");
    assert!(out.contains("The target does not have slot container.3"), "{out}");

    // Chiseled bookshelf (`acceptsItemType` = `#minecraft:bookshelf_books`).
    srv.cmd("setblock 1 201 4 minecraft:chiseled_bookshelf[facing=north]");
    let out = srv.cmd("item replace block 1 201 4 container.2 with minecraft:book");
    assert!(out.contains("Replaced 1 slot(s) at 1, 201, 4 with [Book]"), "{out}");
    let state = srv.server.overworld().world.block_state(BlockPos::new(1, 201, 4));
    assert_eq!(state.property("slot_2_occupied"), Some("true"), "updateState flips slot_2_occupied");
    let out = srv.cmd("execute if items block 1 201 4 container.2 minecraft:book");
    assert!(out.contains("Test passed. Count: 1"), "{out}");
    // `ChiseledBookShelfBlockEntity.setItem` refuses a non-book and the slot keeps its
    // book, while the `SlotAccess.set` still counts the write (the reply reports one slot).
    let out = srv.cmd("item replace block 1 201 4 container.2 with minecraft:stone");
    assert!(out.contains("Replaced 1 slot(s) at 1, 201, 4 with [Stone]"), "{out}");
    let out = srv.cmd("execute if items block 1 201 4 container.2 minecraft:book");
    assert!(out.contains("Test passed. Count: 1"), "{out}");

    // Decorated pot (`ContainerSingleItem`: one slot).
    srv.cmd("setblock 2 201 4 minecraft:decorated_pot");
    let out = srv.cmd("item replace block 2 201 4 container.0 with minecraft:emerald 2");
    assert!(out.contains("Replaced 1 slot(s) at 2, 201, 4 with [Emerald]"), "{out}");
    let out = srv.cmd("execute if items block 2 201 4 container.0 minecraft:emerald");
    assert!(out.contains("Test passed. Count: 2"), "{out}");
    let out = srv.cmd("item replace block 2 201 4 container.1 with minecraft:emerald");
    assert!(out.contains("The target does not have slot container.1"), "{out}");

    // Jukebox (`ContainerSingleItem`, one record slot): `setTheItem` writes `HAS_RECORD`.
    srv.cmd("setblock 3 201 4 minecraft:jukebox[has_record=false]");
    let out = srv.cmd("item replace block 3 201 4 container.0 with minecraft:music_disc_cat");
    assert!(out.contains("Replaced 1 slot(s) at 3, 201, 4 with"), "{out}");
    let state = srv.server.overworld().world.block_state(BlockPos::new(3, 201, 4));
    assert_eq!(state.property("has_record"), Some("true"), "notifyItemChangedInJukebox sets HAS_RECORD");
    let out = srv.cmd("execute if items block 3 201 4 container.0 minecraft:music_disc_cat");
    assert!(out.contains("Test passed. Count: 1"), "{out}");

    // Non-containers keep vanilla's refusal, for the target and the source position.
    srv.cmd("setblock 4 201 4 minecraft:oak_sign");
    let out = srv.cmd("item replace block 4 201 4 container.0 with minecraft:apple");
    assert!(out.contains("Target position 4, 201, 4 is not a container"), "{out}");
    let out = srv.cmd(&format!("item replace entity {N} hotbar.0 from block 4 201 4 container.0"));
    assert!(out.contains("Source position 4, 201, 4 is not a container"), "{out}");
    srv.cmd("setblock 5 201 4 minecraft:campfire");
    let out = srv.cmd("item replace block 5 201 4 container.0 with minecraft:apple");
    assert!(out.contains("Target position 5, 201, 4 is not a container"), "{out}");
}

const TABLE: &str = "minecraft:blocks/diamond_ore";

/// A decorated pot at the platform cell armed with a pending `LootTable` (`setLootBlockEntity`'s shape:
/// a table and a seed, no item).
fn pending_pot(srv: &mut TestServer, pos: BlockPos) {
    srv.cmd(&format!("setblock {} {} {} minecraft:decorated_pot", pos.x, pos.y, pos.z));
    srv.server.overworld_mut().world.decorated_pot_mut(pos).expect("the pot").set_loot_table(TABLE, 7);
}

fn pot_pending(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.decorated_pot(pos).expect("the pot").loot_table_pending().is_some()
}

fn pot_item(srv: &TestServer, pos: BlockPos) -> (String, i32) {
    let item = srv.server.overworld().world.decorated_pot(pos).expect("the pot").item();
    (item.item.name().to_string(), item.count)
}

/// `DecoratedPotBlockEntity.getTheItem` (`DecoratedPotBlockEntity`) runs
/// `unpackLootTable(null)` before it hands the stack out, so a block read of a pot rolls a pending
/// `LootTable` first — trial-chamber pots generate with one and no item. Each read path gets its own
/// pending pot, so the assertions stand alone.
#[test]
fn a_pot_read_rolls_its_pending_loot_table() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // `/item … from block`: `ItemAccessor.getSlots` + `SlotCollection.itemCopies` → `getItem(0)`.
    let from_block = BlockPos::new(2, 201, 2);
    pending_pot(&mut srv, from_block);
    srv.cmd(&format!("item replace entity {N} hotbar.4 with minecraft:emerald 3"));
    let out = srv.cmd(&format!("item replace entity {N} hotbar.4 from block 2 201 2 container.0"));
    assert!(out.contains("Replaced 1 slot(s) on"), "{out}");
    let stack = srv.player(N).inventory.slots[40].0.clone().expect("the rolled stack reached hotbar.4");
    assert_eq!((stack.item.name(), stack.count), ("minecraft:diamond", 1), "getTheItem rolled {TABLE}");
    assert!(!pot_pending(&srv, from_block), "the roll clears the pending LootTable (`setLootTable(null)`)");

    // `/execute if items block`: `countItems` → `itemCopies`.
    let if_items = BlockPos::new(2, 201, 3);
    pending_pot(&mut srv, if_items);
    let out = srv.cmd("execute if items block 2 201 3 container.0 minecraft:diamond");
    assert!(out.contains("Test passed. Count: 1"), "{out}");
    assert!(!pot_pending(&srv, if_items), "if items reads the slot, so the table rolls");

    // `/loot insert block`: `distributeToContainer` reads `getItem(0)` first, and the pot's one slot is
    // full after the roll, so a different drop is refused instead of overwriting it.
    let loot_insert = BlockPos::new(2, 201, 4);
    pending_pot(&mut srv, loot_insert);
    let out = srv.cmd("loot insert 2 201 4 loot minecraft:blocks/emerald_ore");
    assert!(!out.contains("Dropped 1 "), "a full pot refuses the drop: {out}");
    assert_eq!(pot_item(&srv, loot_insert), ("minecraft:diamond".to_string(), 1), "the roll survived");
}

/// The reads that never call `getItem` must leave a pending `LootTable` alone:
/// `ExecuteCommand.countSlots` only asks `SlotCollection.size()` (`ExecuteCommand`), an
/// `/item` slot selection that names no existing slot writes nothing, and `blockReplace` with a zero
/// count writes no slot (`LootCommand`).
#[test]
fn a_pending_table_survives_a_read_free_access() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // `execute if slots block <pot> container.0`: `size()` counts the slot, no `getItem`.
    let slots_pot = BlockPos::new(2, 201, 5);
    pending_pot(&mut srv, slots_pot);
    let out = srv.cmd("execute if slots block 2 201 5 container.0");
    assert!(out.contains("Test passed. Count: 1"), "{out}");
    assert!(pot_pending(&srv, slots_pot), "countSlots never reads the slot");

    // An out-of-range slot selects nothing: `getSlotsFromProvider` returns an empty collection.
    let empty_pot = BlockPos::new(2, 201, 6);
    pending_pot(&mut srv, empty_pot);
    let out = srv.cmd("item replace block 2 201 6 container.1 with minecraft:stone");
    assert!(out.contains("The target does not have slot container.1"), "{out}");
    assert!(pot_pending(&srv, empty_pot), "nothing was read or written");

    // `loot replace block <pos> <slot> 0`: `blockReplace`'s loop runs zero times.
    let zero_pot = BlockPos::new(2, 201, 7);
    pending_pot(&mut srv, zero_pot);
    let out = srv.cmd("loot replace block 2 201 7 container.0 0 loot minecraft:blocks/emerald_ore");
    assert!(!out.contains("Dropped 1 "), "zero slots write nothing: {out}");
    assert!(pot_pending(&srv, zero_pot), "a zero-count replace leaves the table pending");
}

/// A chest with a pending loot table, the state `StructurePiece.createChest` leaves: a table and a
/// seed, no items.
fn pending_chest(srv: &mut TestServer, pos: BlockPos) {
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:chest[facing=north,type=single,waterlogged=false]",
        pos.x, pos.y, pos.z
    ));
    srv.cmd(&format!(
        "data merge block {} {} {} {{LootTable:\"{DUNGEON}\",LootTableSeed:1L}}",
        pos.x, pos.y, pos.z
    ));
}

const DUNGEON: &str = "minecraft:chests/simple_dungeon";

fn chest_items(srv: &TestServer, pos: BlockPos) -> Vec<mc_protocol::item::ItemStack> {
    let be = srv.server.overworld().world.block_entity(pos).expect("the chest BE").clone();
    beichen_world::items_nbt::items_from_be(&be, 27)
}

/// `RandomizableContainerBlockEntity.getItem` rolls a pending `LootTable` before it returns a slot
/// (`RandomizableContainerBlockEntity`), for chests/barrels/shulkers/dispensers/droppers/
/// hoppers/crafters alike, so a generated chest reads as its loot and `/loot insert` refuses to
/// overwrite a filled slot with a different drop. Both chests share a seed, so their rolls match.
#[test]
fn a_chest_read_rolls_its_pending_loot_table() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let read_pos = BlockPos::new(3, 201, 2);
    let insert_pos = BlockPos::new(3, 201, 3);
    pending_chest(&mut srv, read_pos);
    pending_chest(&mut srv, insert_pos);

    // `/item … from block` reads `getItem(0)`, which rolls the pending table into the chest first.
    srv.cmd(&format!("item replace entity {N} hotbar.5 with minecraft:emerald 3"));
    let out = srv.cmd(&format!("item replace entity {N} hotbar.5 from block 3 201 2 container.0"));
    assert!(out.contains("Replaced 1 slot(s) on"), "{out}");
    let rolled = srv.player(N).inventory.slots[41].0.clone().expect("the rolled stack reached hotbar.5");
    assert_ne!(rolled.item.name(), "minecraft:emerald", "the read took the chest's loot, not the seeded stack");
    let read_items = chest_items(&srv, read_pos);
    assert_eq!(read_items[0].item.name(), rolled.item.name(), "the read is the chest's rolled slot 0");
    let out = srv.cmd("data get block 3 201 2 LootTable");
    assert!(!out.contains(DUNGEON), "getItem(0) cleared the pending LootTable: {out}");

    // `/loot insert` reads the rolled slot 0, cannot merge the emerald into it, and fills the next empty
    // slot instead — the same seeded roll is untouched, plus exactly one more emerald.
    let out = srv.cmd("loot insert 3 201 3 loot minecraft:blocks/emerald_ore");
    assert!(out.contains("Dropped 1 "), "{out}");
    let items = chest_items(&srv, insert_pos);
    assert_eq!(items[0].item.name(), read_items[0].item.name(), "slot 0 holds the roll, not the drop: {items:?}");
    let rolled_emeralds: i32 =
        read_items.iter().filter(|s| s.item.name() == "minecraft:emerald").map(|s| s.count).sum();
    let after: i32 = items.iter().filter(|s| s.item.name() == "minecraft:emerald").map(|s| s.count).sum();
    assert_eq!(after, rolled_emeralds + 1, "the inserted emerald is extra: {items:?}");
}

/// `ShulkerBoxBlockEntity` keeps its `itemStacks` list live (`ShulkerBoxBlockEntity`) and
/// `getItem` rolls the pending table into it. Command reads go through
/// `World::shulker_box`, which `World::set_block_entity` does not reload, so the roll has to land in
/// the cache itself — otherwise the read sees the pre-roll box and a later write erases the roll.
#[test]
fn a_shulker_read_rolls_into_the_live_shulker_box() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let pos = BlockPos::new(4, 201, 2);
    srv.cmd("setblock 4 201 2 minecraft:shulker_box");
    srv.cmd(&format!(r#"data merge block 4 201 2 {{LootTable:"{DUNGEON}",LootTableSeed:1L}}"#));

    // `/item … from block` reads `getItem(slot)` through the typed cache.
    srv.cmd(&format!("item replace entity {N} hotbar.6 with minecraft:emerald 3"));
    let out = srv.cmd(&format!("item replace entity {N} hotbar.6 from block 4 201 2 container.0"));
    assert!(out.contains("Replaced 1 slot(s) on"), "{out}");
    let rolled = srv.player(N).inventory.slots[42].0.clone().expect("the rolled stack reached hotbar.6");
    assert_ne!(rolled.item.name(), "minecraft:emerald", "the read took the box's loot");
    let cache = srv.server.overworld().world.shulker_box(pos).expect("the box").items.clone();
    assert_eq!(cache[0].item.name(), rolled.item.name(), "the live box holds the roll: {cache:?}");
    assert_eq!(cache.len(), 27, "a shulker box has 27 slots");

    // A later command write reads the same cache and keeps the roll: `set_count` needs a non-empty slot.
    let out = srv.cmd(r#"item modify block 4 201 2 container.0 {function:"minecraft:set_count",count:2}"#);
    assert!(!out.contains("No targets accepted"), "the roll is still readable: {out}");
    let cache = srv.server.overworld().world.shulker_box(pos).expect("the box").items.clone();
    assert_eq!((cache[0].item.name(), cache[0].count), (rolled.item.name(), 2), "slot 0 kept and modified: {cache:?}");
    assert!(cache.iter().filter(|s| !s.is_empty()).count() >= 1, "the write did not erase the box: {cache:?}");
}

/// `LootTable.fill` fills through `Container.setItem` (`LootTable`), so an unpack pulses
/// the comparators (`BaseContainerBlockEntity.setItem` → `setChanged`) and re-enables a
/// crafter slot it writes (`CrafterBlockEntity.setItem`) — on the command read paths too.
#[test]
fn a_container_roll_pulses_the_comparator_and_reenables_crafter_slots() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let comparator = BlockPos::new(5, 201, 5);
    let chest = BlockPos::new(4, 201, 5);
    srv.cmd("setblock 5 201 5 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.cmd("setblock 4 201 5 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.cmd(&format!(r#"data merge block 4 201 5 {{LootTable:"{DUNGEON}",LootTableSeed:1L}}"#));
    srv.tick_n(4);
    let output = |srv: &TestServer| {
        srv.server.overworld().world.block_entity(comparator).and_then(|t| t.get_int("OutputSignal")).unwrap_or(0)
    };
    assert_eq!(output(&srv), 0, "an unread pending chest reads 0");
    // `execute if items` reads slot 0, which rolls the table into the chest.
    srv.cmd("execute if items block 4 201 5 container.0 minecraft:dirt");
    srv.tick_n(2);
    assert!(output(&srv) > 0, "the roll's setItem pulses the comparator: {}", output(&srv));
    assert!(!chest_items(&srv, chest)[0].is_empty(), "the roll filled the chest");

    // A crafter whose slot 0 is disabled: the filled slot is re-enabled by `CrafterBlockEntity.setItem`.
    srv.cmd("setblock 4 201 6 minecraft:crafter[orientation=north_up,triggered=false]");
    srv.cmd(&format!(
        r#"data merge block 4 201 6 {{disabled_slots:[I;0],LootTable:"{DUNGEON}",LootTableSeed:1L}}"#
    ));
    assert!(srv.cmd("data get block 4 201 6 disabled_slots").contains("[I; 0]"), "slot 0 starts disabled");
    srv.cmd("execute if items block 4 201 6 container.0 minecraft:dirt");
    let disabled = srv.cmd("data get block 4 201 6 disabled_slots");
    assert!(!disabled.contains("0]"), "a loot-filled crafter slot is re-enabled: {disabled}");
    assert!(!chest_items(&srv, BlockPos::new(4, 201, 6))[0].is_empty(), "the loot filled the crafter");
}

/// `ItemCommands.getItems` resolves the `modifier` before `ItemAccessor.getSlots` reads the source
/// (`ResourceOrIdArgument.getLootModifier`, ItemCommands), so a bad modifier fails the command
/// without touching a pending source container. The registry-id form is rejected while the argument is
/// parsed; the inline SNBT form is decoded by the handler, which must still come before the read.
#[test]
fn an_unknown_source_modifier_leaves_the_pending_table_pending() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    srv.cmd("setblock 4 201 7 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.cmd(&format!(r#"data merge block 4 201 7 {{LootTable:"{DUNGEON}",LootTableSeed:1L}}"#));
    let out = srv.cmd(&format!(
        r#"item replace entity {N} hotbar.7 from block 4 201 7 container.0 {{function:"minecraft:not_a_loot_function"}}"#
    ));
    assert!(out.contains("Failed to parse") || out.contains("not_a_loot_function"), "{out}");
    let pending = srv.cmd("data get block 4 201 7 LootTable");
    assert!(pending.contains(DUNGEON), "the source was never read, so the table is still pending: {pending}");

    // The registry-id form never reaches the handler (the parser resolves it), so it cannot read either.
    let out = srv.cmd(&format!("item replace entity {N} hotbar.8 from block 4 201 7 container.0 does:not_exist"));
    assert!(out.contains("Can't find element 'does:not_exist'"), "{out}");
    let pending = srv.cmd("data get block 4 201 7 LootTable");
    assert!(pending.contains(DUNGEON), "{pending}");
}

/// A shulker box's contents live in `World::shulker_box` (`ShulkerBoxBlockEntity.itemStacks`), and
/// every compound write refreshes it (`World::set_block_entity` → `reload_block_entity`). A hopper pulls
/// through the generic NBT path and writes back with `write_plain`, so after a drain the command read and
/// the menu snapshot must both see the emptied slot.
#[test]
fn a_hopper_write_reaches_the_live_shulker_box() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let pos = BlockPos::new(4, 201, 2);
    srv.cmd("setblock 4 201 2 minecraft:shulker_box");
    srv.cmd("item replace block 4 201 2 container.0 with minecraft:stone 1");
    // The hopper below pulls the box's one stone and pushes it into the chest under it.
    srv.cmd("setblock 4 200 2 minecraft:hopper[facing=down]");
    srv.cmd("setblock 4 199 2 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.tick_n(30);

    let be = srv.server.overworld().world.block_entity(pos).expect("the box BE").clone();
    assert!(beichen_world::items_nbt::items_from_be(&be, 27)[0].is_empty(), "the hopper drained the box");
    let cache = srv.server.overworld().world.shulker_box(pos).expect("the box").items.clone();
    assert!(cache[0].is_empty(), "the live box follows the hopper's compound write: {cache:?}");

    // `/item … from block` reads the live box, so the drained slot reads as empty.
    srv.cmd(&format!("item replace entity {N} hotbar.8 with minecraft:emerald 3"));
    let out = srv.cmd(&format!("item replace entity {N} hotbar.8 from block 4 201 2 container.0"));
    assert!(out.contains("Replaced 1 slot(s) on"), "{out}");
    assert!(srv.player(N).inventory.slots[44].0.is_none(), "the read sees the drained slot");

    // The menu snapshots the same list.
    let eid = srv.eid(N);
    assert!(beichen_server::gameplay::containers::open_shulker_menu(&mut srv.server, eid, pos), "the box opens");
    let locals = &srv.player(N).open_menu.as_ref().expect("the box menu").locals;
    assert!(locals[0].0.is_none(), "the menu shows the drained box: {:?}", locals[0]);
}

/// `HopperBlockEntity.setItem` overrides the base and never calls `setChanged`
/// (`HopperBlockEntity`), so a loot fill into a pending hopper updates no comparator, unlike
/// the `BaseContainerBlockEntity` family.
#[test]
fn a_roll_into_a_pending_hopper_leaves_the_comparator_alone() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let comparator = BlockPos::new(5, 201, 5);
    let hopper = BlockPos::new(4, 201, 5);
    srv.cmd("setblock 5 201 5 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.cmd("setblock 4 201 5 minecraft:hopper[facing=down]");
    srv.cmd(&format!(r#"data merge block 4 201 5 {{LootTable:"{DUNGEON}",LootTableSeed:1L}}"#));
    srv.tick_n(4);
    let output = |srv: &TestServer| {
        srv.server.overworld().world.block_entity(comparator).and_then(|t| t.get_int("OutputSignal")).unwrap_or(0)
    };
    assert_eq!(output(&srv), 0, "an unread pending hopper reads 0");
    srv.cmd("execute if items block 4 201 5 container.0 minecraft:dirt");
    srv.tick_n(2);
    assert_eq!(output(&srv), 0, "a hopper fill never calls setChanged (HopperBlockEntity)");
    let be = srv.server.overworld().world.block_entity(hopper).expect("the hopper BE").clone();
    assert!(!beichen_world::items_nbt::items_from_be(&be, 5)[0].is_empty(), "the roll filled the hopper");
}

/// `ShulkerBoxBlockEntity.loadFromTag` replaces only `itemStacks`: a compound write from a
/// menu flush (`flush_shulker` → `shulker::persist` → `set_block_entity`) or a hopper pull must keep the
/// live `openCount`/`animationStatus`. Replacing the object would reset the count, and the
/// close would decrement 0 to -1 and broadcast 255 instead of closing the lid.
#[test]
fn a_menu_flush_and_a_hopper_pull_keep_the_open_shulker_count() {
    use mc_protocol::packets::play_clientbound_world as wp;
    use mc_protocol::item::Slot;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let pos = BlockPos::new(4, 201, 4);
    srv.cmd("setblock 4 201 4 minecraft:shulker_box");
    srv.cmd("item replace block 4 201 4 container.0 with minecraft:stone 5");
    srv.cmd("setblock 4 200 4 minecraft:hopper[facing=down]");
    srv.cmd("setblock 4 199 4 minecraft:chest[facing=north,type=single,waterlogged=false]");
    let eid = srv.eid(N);
    let level = srv.player(N).level;
    let stone = mc_data::item::Item::from_name("minecraft:stone").expect("stone");

    assert!(
        beichen_server::gameplay::containers::open_shulker_menu(&mut srv.server, eid, pos),
        "the box opens"
    );
    let open_count = |srv: &TestServer| srv.server.overworld().world.shulker_box(pos).expect("the box").open_count;
    assert_eq!(open_count(&srv), 1, "the opener counted");

    // The menu flush writes the box (`shulker::persist` → `set_block_entity`).
    srv.player_mut(N).open_menu.as_mut().expect("the box menu").locals[0] =
        Slot(Some(mc_protocol::item::ItemStack { item: stone, count: 3, patch: Default::default() }));
    beichen_server::gameplay::containers::flush_shulker(&mut srv.server, eid);
    assert_eq!(open_count(&srv), 1, "a menu flush keeps the live open count");
    assert_eq!(
        srv.server.overworld().world.shulker_box(pos).expect("the box").items[0].count,
        3,
        "the flush wrote the box"
    );
    let animation = srv.server.overworld().world.shulker_box(pos).expect("the box").animation_status;
    assert_ne!(format!("{animation:?}"), "Closed", "the lid stays opening while the box is open");

    // A hopper pull while it is open writes the compound again.
    srv.tick_n(20);
    let box_now = srv.server.overworld().world.shulker_box(pos).expect("the box");
    assert_eq!(box_now.open_count, 1, "a hopper write keeps the live open count");
    assert!(box_now.items[0].count < 3, "the hopper pulled a stone: {:?}", box_now.items[0]);

    // The close: the lid goes 1 → 0, never 255.
    let block = srv.server.overworld().world.block_state(pos).block();
    beichen_server::gameplay::containers::on_shulker_close(&mut srv.server, level, pos, block, Some(eid), None);
    assert_eq!(open_count(&srv), 0, "the close decrements the real opener");
    srv.tick_n(2);
    c.barrier(&mut srv);
    let events: Vec<wp::BlockEvent> = c.all::<wp::BlockEvent>().into_iter().filter(|e| e.pos == pos).collect();
    assert!(events.iter().any(|e| e.b1 == 0), "the lid closes with count 0: {events:?}");
    assert!(!events.iter().any(|e| e.b1 == 255), "never the false 255 count: {events:?}");
}
