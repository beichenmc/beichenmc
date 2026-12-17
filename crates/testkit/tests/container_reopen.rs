//! Container replacement, disconnect and shutdown.
//!
//! Vanilla `ServerPlayer.openMenu` (`ServerPlayer`) closes the open menu before it
//! builds the new one (`if (this.containerMenu != this.inventoryMenu)
//! this.closeContainer();`), unconditionally — there is no duplicate-open check, and the block's
//! `useWithoutItem` calls it on every click (`ChestBlock`). The close runs
//! `AbstractContainerMenu.removed` (`AbstractContainerMenu`), which returns the cursor
//! stack to the player inventory, and `stopOpen`, which balances the lid's opener count before the
//! fresh open counts it again. Replacing the menu in place instead loses the cursor stack and leaves
//! the old menu's `stopOpen` unrun (`open_count` leaks, the lid stays open forever).

use beichen_net::offline_uuid;
use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TempWorld, TestServer};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "ReopenBot";
const BOX: BlockPos = BlockPos::new(2, 201, 0);
const CHEST: BlockPos = BlockPos::new(2, 201, 0);
const EXIT_MARK: &str = "minecraft:netherite_ingot";
const EXIT_COUNT: i32 = 5;

/// A survival player at (0.5, 201, 0.5) with a shulker box at [`BOX`] holding three diamond blocks
/// in its first slot (set in the block entity, so the window's first open reads it).
fn boot_shulker() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("setblock 2 201 0 minecraft:shulker_box[facing=up]");
    srv.cmd("data merge block 2 201 0 {Items:[{id:\"minecraft:diamond_block\",count:3,Slot:0b}]}");
    c.sync(&mut srv, 8);
    (srv, c)
}

/// A survival player with a chest at [`CHEST`] holding five stones in its first slot.
fn boot_chest() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("setblock 2 201 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.cmd("data merge block 2 201 0 {Items:[{id:\"minecraft:stone\",count:5,Slot:0b}]}");
    c.sync(&mut srv, 8);
    (srv, c)
}

fn box_count(srv: &TestServer) -> i32 {
    srv.server.overworld().world.shulker_box(BOX).map(|s| s.items[0].count).unwrap_or(0)
}

fn box_openers(srv: &TestServer) -> i32 {
    srv.server.overworld().world.shulker_box(BOX).map(|s| s.open_count).unwrap_or(-1)
}

#[test]
fn a_second_open_of_the_same_shulker_returns_the_cursor_and_balances_the_lid() {
    let (mut srv, mut c) = boot_shulker();
    c.place(&mut srv, BOX, 1);
    c.sync(&mut srv, 4);
    let first_id = c.open_id;
    assert!(first_id != 0, "the shulker window must open");
    assert_eq!(box_count(&srv), 3, "the box is read from its block entity on open");
    assert_eq!(box_openers(&srv), 1, "one opener");

    // Put the whole box stack on the cursor: `PICKUP` on slot 0 takes all three.
    c.click_open(&mut srv, 0);
    assert_eq!(c.carried_name(), Some("minecraft:diamond_block"), "the click put the stack on the cursor");
    assert_eq!(box_count(&srv), 0, "the click emptied the live box slot");

    // A second `use` on the same box (a crafted packet: a stock client's screen eats the click).
    // Vanilla closes the open menu first and then opens a fresh one.
    c.clear_journal();
    c.place_at_from_here(&mut srv, BOX, 1, Vec3 { x: 0.5, y: 0.0, z: 0.5 });
    c.sync(&mut srv, 4);

    assert_ne!(c.open_id, first_id, "the replacement menu gets a new window id");
    let closes: Vec<i32> = c.all::<wp::ContainerClose>().iter().map(|p| p.container_id).collect();
    assert_eq!(closes, vec![first_id], "the open window closes before the new one opens");
    assert_eq!(
        c.inv_count("diamond_block"),
        3,
        "the cursor stack returned to the inventory instead of vanishing",
    );
    assert_eq!(c.carried_name(), None, "the new menu starts with an empty cursor");
    assert_eq!(box_openers(&srv), 1, "close(0) then open(1): the lid counts exactly one viewer");

    // Closing the replacement drops the lid and loses nothing.
    c.close_menu(&mut srv);
    c.sync(&mut srv, 2);
    assert_eq!(box_openers(&srv), 0, "the last close drops the lid");
    assert_eq!(c.inv_count("diamond_block"), 3, "the stack survives the whole sequence");
}

#[test]
fn a_second_open_of_the_same_chest_returns_the_cursor_and_balances_the_lid() {
    // The chest path is the one whose duplicate-open check (`menu_is_on`) was deleted: vanilla
    // `ChestBlock.useWithoutItem` (`ChestBlock`) always calls `player.openMenu`, which
    // closes first (`ServerPlayer`).
    let (mut srv, mut c) = boot_chest();
    c.place(&mut srv, CHEST, 1);
    c.sync(&mut srv, 4);
    let first_id = c.open_id;
    assert!(first_id != 0, "the chest window must open");
    assert_eq!(srv.server.worlds.chest_open_counts.get(&(LevelId::OVERWORLD, CHEST)).copied(), Some(1));

    c.click_open(&mut srv, 0);
    assert_eq!(c.carried_name(), Some("minecraft:stone"), "the click put the stack on the cursor");

    c.clear_journal();
    c.place_at_from_here(&mut srv, CHEST, 1, Vec3 { x: 0.5, y: 0.0, z: 0.5 });
    c.sync(&mut srv, 4);

    assert_ne!(c.open_id, first_id, "a fresh window opens");
    assert_eq!(
        c.inv_count("stone"),
        5,
        "the cursor stack returned to the inventory instead of vanishing",
    );
    assert_eq!(c.carried_name(), None, "the new menu starts with an empty cursor");
    assert_eq!(
        srv.server.worlds.chest_open_counts.get(&(LevelId::OVERWORLD, CHEST)).copied(),
        Some(1),
        "close(0) then open(1): one opener",
    );

    c.close_menu(&mut srv);
    c.sync(&mut srv, 2);
    assert!(
        !srv.server.worlds.chest_open_counts.contains_key(&(LevelId::OVERWORLD, CHEST)),
        "the last close stops the chest's opener",
    );
}

#[test]
fn blocked_chest_does_not_replace_the_open_menu() {
    let (mut srv, mut c) = boot_chest();
    c.place(&mut srv, CHEST, 1);
    c.sync(&mut srv, 4);
    let first_id = c.open_id;
    assert_ne!(first_id, 0, "the unobstructed chest opens");

    // ChestBlock.getMenuProvider (ChestBlock)
    // returns null once blocked, so useWithoutItem never calls openMenu.
    srv.cmd("setblock 2 202 0 minecraft:stone");
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.place_at_from_here(&mut srv, CHEST, 1, Vec3 { x: 0.5, y: 0.0, z: 0.5 });
    c.sync(&mut srv, 4);

    assert!(c.all::<wp::ContainerClose>().is_empty(), "a providerless use must not send a close");
    assert!(c.all::<wp::OpenScreen>().is_empty(), "a blocked chest cannot open a fresh screen");
    assert_eq!(c.open_id, first_id);
    assert_eq!(srv.server.worlds.chest_open_counts.get(&(LevelId::OVERWORLD, CHEST)), Some(&1));
}

#[test]
fn obstructed_ender_chest_or_shulker_box_leaves_current_chest_open() {
    let (mut srv, mut c) = boot_chest();
    c.place(&mut srv, CHEST, 1);
    c.sync(&mut srv, 4);
    let first_id = c.open_id;
    assert_ne!(first_id, 0, "the current chest opens");

    // Neither openMenu call is reached: EnderChestBlock checks for a conductor,
    // and ShulkerBoxBlock tests collision with the closed box's lid.
    srv.cmd("setblock 2 202 1 minecraft:stone");
    let target = BlockPos::new(2, 201, 1);
    for container in ["ender_chest", "shulker_box[facing=up]"] {
        srv.cmd(&format!("setblock 2 201 1 minecraft:{container}"));
        c.sync(&mut srv, 2);
        c.clear_journal();
        c.place_from_here(&mut srv, target, 4);
        c.sync(&mut srv, 4);
        assert!(c.all::<wp::ContainerClose>().is_empty(), "{container} must not send a close");
        assert!(c.all::<wp::OpenScreen>().is_empty(), "{container} is obstructed");
        assert_eq!(c.open_id, first_id);
    }
}

#[test]
fn missing_block_entity_leaves_current_chest_open() {
    use mc_data::math::ChunkPos;
    let (mut srv, mut c) = boot_chest();
    c.place(&mut srv, CHEST, 1);
    c.sync(&mut srv, 4);
    let first_id = c.open_id;
    assert_ne!(first_id, 0, "the current chest opens");

    let target = BlockPos::new(2, 201, 1);
    for container in ["barrel", "ender_chest", "shulker_box", "chest"] {
        srv.cmd(&format!("setblock 2 201 1 minecraft:{container}"));
        // Exercise the provider gate without clearing the block state.
        let world = &mut srv.server.overworld_mut().world;
        assert!(world.block_entity(target).is_some());
        world.chunks.get_mut(&ChunkPos::new(0, 0)).unwrap().chunk.remove_block_entity(target);
        c.clear_journal();
        c.place_from_here(&mut srv, target, 4);
        c.sync(&mut srv, 4);
        assert!(c.all::<wp::ContainerClose>().is_empty(), "{container} must not send a close");
        assert!(c.all::<wp::OpenScreen>().is_empty(), "{container} has no provider");
        assert_eq!(c.open_id, first_id);
    }
}

#[test]
fn disconnect_drops_the_chest_cursor_once() {
    check_chest_cursor_on_exit(false);
}

#[test]
fn stop_and_reboot_preserve_the_chest_cursor_once() {
    check_chest_cursor_on_exit(true);
}

#[test]
fn stop_and_reboot_preserve_the_table_crafting_grid_once() {
    check_crafting_grid_on_stop(true);
}

#[test]
fn stop_and_reboot_preserve_the_player_crafting_grid_once() {
    check_crafting_grid_on_stop(false);
}

#[test]
fn stop_saves_a_cursor_dropped_in_a_chunk_that_has_not_been_read_yet() {
    check_unread_cursor_on_stop(false);
}

#[test]
fn stop_saves_a_cursor_while_teleport_destination_is_pending() {
    check_unread_cursor_on_stop(true);
}

fn check_unread_cursor_on_stop(prewarm: bool) {
    let (world, mut srv, mut c) = boot_exit_fixture();
    srv.cmd(&format!("give {N} {EXIT_MARK} {EXIT_COUNT}"));
    let flat = c.wait_inv_slot(&mut srv, EXIT_MARK);
    c.click(&mut srv, flat);
    assert_eq!(c.carried_name(), Some(EXIT_MARK));
    let dest = ChunkPos::new(64, 64);
    if prewarm {
        // `/tp` prewarms the landing ring immediately. No tick has
        // installed its entity payload when `/stop` follows it.
        let out = srv.cmd(&format!("tp {N} 1024.5 300 1024.5"));
        assert!(out.contains("Teleported"), "{out}");
        assert_eq!(srv.player(N).pos.x, 1024.5);
        let world = &srv.server.overworld().world;
        assert!(world.entity_chunks.contains_key(&dest) && !world.entities_loaded(dest));
    } else {
        // A server-side move without prewarm must request the first read
        // at shutdown, before storing the new drop.
        srv.player_mut(N).pos = Vec3::new(1024.5, 300.0, 1024.5);
        assert!(!srv.server.overworld().world.entity_chunks.contains_key(&dest));
    }

    let mut srv = stop_and_reboot(&world, srv, BlockPos::new(1024, 300, 1024));
    assert_marker_only_on_ground(&world, &mut srv);
}

fn boot_exit_fixture() -> (TempWorld, TestServer, FakeClient) {
    let world = TempWorld::empty().expect("fresh world");
    let mut srv = TestServer::over_world(world.path()).expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    assert!(c.joined);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (world, srv, c)
}

/// `PlayerList.remove` saves before removing the player
/// (`PlayerList`).
/// The removed/disconnected player's menu drops the cursor
/// (`AbstractContainerMenu`).
fn check_chest_cursor_on_exit(stop: bool) {
    let (world, mut srv, mut c) = boot_exit_fixture();
    assert_eq!(srv.count_item(N, EXIT_MARK), 0);
    assert_eq!(ground_stack_count(&srv), 0);
    srv.cmd("setblock 2 201 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.cmd(&format!("item replace block 2 201 0 container.0 with {EXIT_MARK} {EXIT_COUNT}"));
    c.place(&mut srv, CHEST, 1);
    c.until(&mut srv, "chest with marker open", 3000, |c| {
        c.open_id != 0 && c.open_slot_name(0) == Some(EXIT_MARK)
    });
    c.click_open(&mut srv, 0);
    c.until_server(&mut srv, "marker on the server cursor", 3000, |s| {
        s.players.players.values().find(|p| p.identity.name == N)
            .and_then(|p| p.open_menu.as_ref())
            .and_then(|menu| menu.carried.0.as_ref())
            .is_some_and(|stack| stack.item.name() == EXIT_MARK && stack.count == EXIT_COUNT)
    });
    assert_eq!(c.carried_name(), Some(EXIT_MARK));
    assert!(c.open_stack(0).0.is_none(), "the source slot is empty");
    assert_eq!(srv.count_item(N, EXIT_MARK), 0);
    assert_eq!(ground_stack_count(&srv), 0);

    if stop {
        srv = stop_and_reboot(&world, srv, CHEST);
    } else {
        c.quit(&mut srv);
        srv.tick_until("chest viewer disconnected", 3000, |s| {
            s.players.players.values().all(|p| p.identity.name != N)
        });
        beichen_world::fswriter::drain();
    }

    let chest = srv.cmd("data get block 2 201 0 Items");
    assert!(chest.ends_with("[]"), "empty source chest: {chest}");
    assert_marker_only_on_ground(&world, &mut srv);
}

/// `CraftingMenu.removed` and `InventoryMenu.removed` both call `clearContainer` on their inputs
/// (`CraftingMenu`,
/// `InventoryMenu`).
fn check_crafting_grid_on_stop(table: bool) {
    let (world, mut srv, mut c) = boot_exit_fixture();
    srv.cmd(&format!("give {N} {EXIT_MARK} {EXIT_COUNT}"));
    let flat = c.wait_inv_slot(&mut srv, EXIT_MARK);
    let input = if table {
        srv.cmd("setblock 2 201 0 minecraft:crafting_table");
        c.place(&mut srv, CHEST, 1);
        c.until(&mut srv, "crafting table open", 3000, |c| c.open_id != 0 && !c.open_items.is_empty());
        // The 10 crafting slots precede the player's flat slots 9..=44.
        c.click_open(&mut srv, flat + 1);
        c.click_open(&mut srv, 1);
        srv.player(N).open_menu.as_ref().expect("table still open").locals[1].0.as_ref()
    } else {
        c.click(&mut srv, flat);
        c.click(&mut srv, 1);
        srv.player(N).craft_grid[0].0.as_ref()
    };
    let input = input.expect("input stack staged on the server");
    assert_eq!((input.item.name(), input.count), (EXIT_MARK, EXIT_COUNT));
    assert_eq!(c.carried_name(), None);
    assert_eq!(srv.count_item(N, EXIT_MARK), 0);
    assert_eq!(ground_stack_count(&srv), 0);

    let mut srv = stop_and_reboot(&world, srv, CHEST);
    assert_marker_only_on_ground(&world, &mut srv);
}

fn stop_and_reboot(world: &TempWorld, mut srv: TestServer, load_at: BlockPos) -> TestServer {
    // Run the production stop save with the socket still open, then reboot the same files.
    beichen_server::tick::save_on_stop(&mut srv.server);
    drop(srv);
    let mut srv = TestServer::over_world(world.path()).expect("reboot");
    srv.ensure_chunks(load_at, 1);
    srv.settle_entities();
    srv
}

fn assert_marker_only_on_ground(world: &TempWorld, srv: &mut TestServer) {
    let uuid = offline_uuid(N);
    let file = world.path().join("players/data").join(format!("{uuid}.dat"));
    let (_, root) = mc_nbt::read_gzip_named(&std::fs::read(file).expect("saved player file"))
        .expect("saved player NBT");
    let inventory = root.get_list("Inventory")
        .expect("saved inventory")
        .iter()
        .filter_map(|tag| match tag {
            mc_nbt::Tag::Compound(entry) if entry.get_str("id") == Some(EXIT_MARK) => entry.get_int("count"),
            _ => None,
        })
        .sum::<i32>();
    let ground = ground_stack_count(srv);
    let rejoin = FakeClient::connect(srv, N);
    assert!(rejoin.joined);
    assert_eq!(rejoin.carried_name(), None, "the cursor is not restored from player data");
    assert!(srv.player(N).inventory.carried.0.is_none());
    assert_eq!((inventory, ground), (0, EXIT_COUNT), "marker units in player file and on ground");
}

fn ground_stack_count(srv: &TestServer) -> i32 {
    srv.server.overworld().entities.iter().filter_map(|e| match &e.data {
        EntData::Item { stack, .. } if stack.item.name() == EXIT_MARK => Some(stack.count),
        _ => None,
    }).sum()
}

/// BUG #17: a vanilla menu opened while a stack sits on the container-0 cursor must not void it. The new menu starts
/// with its own empty `carried` (`ServerPlayer.openMenu` → `initMenu`, `ServerPlayer`), so the server's
/// cursor stack went back into the inventory only for plugin GUIs; for every vanilla opener the next click's cursor
/// mirror or the close's reset overwrote it (64 diamonds → 0 in inventory, chest and on the ground).
#[test]
fn a_vanilla_menu_opened_over_a_container_zero_cursor_does_not_void_it() {
    let server_count = |srv: &TestServer| -> i32 {
        srv.player(N)
            .inventory
            .slots
            .iter()
            .filter_map(|s| s.0.as_ref())
            .filter(|s| s.item.name() == "minecraft:diamond")
            .map(|s| s.count)
            .sum()
    };
    let (mut srv, mut c) = boot_chest();
    srv.cmd(&format!("clear {N}"));
    srv.give(N, "diamond", 64);
    c.sync(&mut srv, 4);
    let slot = c.inv_slot("diamond").expect("diamonds in the inventory") as i16;

    // Container 0: the whole stack goes to the cursor.
    c.click(&mut srv, slot);
    assert_eq!(c.carried_name(), Some("minecraft:diamond"), "the click put the stack on the cursor");
    assert_eq!(server_count(&srv), 0, "the stack left the inventory slot");

    // Open the chest with the cursor held (a crafted packet: a stock client's inventory screen eats the click).
    c.place_at_from_here(&mut srv, CHEST, 1, Vec3 { x: 0.5, y: 0.0, z: 0.5 });
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the chest window opens");
    assert_eq!(c.carried_name(), None, "the new menu starts with an empty cursor");
    assert!(srv.player(N).inventory.carried.0.is_none(), "the server cursor is empty too");
    assert_eq!(server_count(&srv), 64, "the stack is back in the inventory, not voided");

    // A click inside the new menu and the close must not lose it either.
    c.click_open(&mut srv, 5);
    c.close_menu(&mut srv);
    c.sync(&mut srv, 4);
    assert_eq!(server_count(&srv), 64, "the stack survives the click and the close");
    assert_eq!(c.inv_count("diamond"), 64, "the client sees it too");
}

/// Closing an open container while holding an item on the cursor must explicitly clear the
/// client's cursor via `SetCursorItem(Empty)` (via `menu.remote_carried` handoff), while
/// closing with an already-empty cursor emits no spurious `SetCursorItem`.
#[test]
fn closing_open_menu_while_carrying_item_sends_empty_cursor_item() {
    let (mut srv, mut c) = boot_chest();
    srv.cmd(&format!("clear {N}"));
    srv.give(N, "shield", 1);
    c.sync(&mut srv, 4);

    // Open chest and pick up the shield from player inventory inside the chest menu.
    c.place_at_from_here(&mut srv, CHEST, 1, Vec3 { x: 0.5, y: 0.0, z: 0.5 });
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "chest opened");

    let shield_flat = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .enumerate()
        .find_map(|(i, s)| s.0.as_ref().filter(|st| st.item.name() == "minecraft:shield").map(|_| i))
        .expect("shield in player inventory");
    let menu_slot = srv
        .player(N)
        .open_menu
        .as_ref()
        .expect("open menu")
        .slots
        .iter()
        .enumerate()
        .find_map(|(i, d)| matches!(d.backing, beichen_menu::Backing::Inv(f) if f == shield_flat).then_some(i as i16))
        .expect("shield slot mapped in open menu");

    c.click_open(&mut srv, menu_slot);
    c.sync(&mut srv, 2);
    assert_eq!(c.carried_name(), Some("minecraft:shield"), "shield sits on cursor inside chest");

    // Close chest while still holding shield on cursor -> client must receive SetCursorItem(Empty).
    c.clear_journal();
    c.close_menu(&mut srv);
    c.sync(&mut srv, 4);
    let cursor_pkts: Vec<_> = c.all::<wp::SetCursorItem>();
    assert!(
        cursor_pkts.iter().any(|p| p.contents.0.is_none()),
        "closing open menu while carrying an item must send SetCursorItem(Empty), got {cursor_pkts:?}"
    );
    assert_eq!(c.carried_name(), None, "client cursor is cleared");
    assert_eq!(c.inv_count("shield"), 1, "shield returned to player inventory");

    // Reopen and close with an empty cursor -> no spurious SetCursorItem packet.
    c.place_at_from_here(&mut srv, CHEST, 1, Vec3 { x: 0.5, y: 0.0, z: 0.5 });
    c.sync(&mut srv, 4);
    c.clear_journal();
    c.close_menu(&mut srv);
    c.sync(&mut srv, 4);
    let empty_close_pkts: Vec<_> = c.all::<wp::SetCursorItem>();
    assert!(
        empty_close_pkts.is_empty(),
        "closing an open menu with an empty cursor must not emit spurious SetCursorItem, got {empty_close_pkts:?}"
    );
}
