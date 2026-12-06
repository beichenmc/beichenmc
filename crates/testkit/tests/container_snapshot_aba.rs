//! Concurrent viewers of snapshot-backed block containers must not be able to
//! restore an item stack that another viewer already took. Vanilla's slots read
//! and write the live container directly (`ChestMenu`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const A: &str = "SnapshotA";
const B: &str = "SnapshotB";
const CONTAINER: BlockPos = BlockPos::new(2, 201, 0);
const ITEM: &str = "minecraft:gold_ingot";
const COUNT: i32 = 64;

fn player_slot(container_slots: usize, flat: i16) -> i16 {
    if flat >= 36 {
        (container_slots + 27 + (flat - 36) as usize) as i16
    } else {
        (container_slots + (flat - 9) as usize) as i16
    }
}

fn item_total(srv: &TestServer) -> i32 {
    let mut total = srv
        .server
        .overworld()
        .world
        .block_entity(CONTAINER)
        .map(|be| {
            beichen_world::items_nbt::items_from_be(be, 27)
                .iter()
                .filter(|stack| stack.item.name() == ITEM)
                .map(|stack| stack.count)
                .sum::<i32>()
        })
        .unwrap_or(0);
    for name in [A, B] {
        let player = srv.player(name);
        total += player
            .inventory
            .slots
            .iter()
            .chain(std::iter::once(&player.inventory.carried))
            .filter_map(|slot| slot.0.as_ref())
            .filter(|stack| stack.item.name() == ITEM)
            .map(|stack| stack.count)
            .sum::<i32>();
    }
    total
}

/// Dispatch one real container-click packet without a server tick between
/// viewers. The clients built the windows; the tick-thread handler order is
/// explicit so the ABA cannot be healed by the per-player tick refresh.
fn click_on_server(srv: &mut TestServer, name: &str, slot: i16) {
    use beichen_server::gameplay::inventory::handle_container_click;
    let (eid, container, state) = {
        let player = srv.player(name);
        let menu = player.open_menu.as_ref().unwrap_or_else(|| panic!("{name} has no open menu"));
        (player.eid, menu.id, menu.state_id)
    };
    handle_container_click(
        &mut srv.server,
        eid,
        container,
        state,
        slot,
        0,
        0,
        Vec::new(),
        mc_protocol::item::HashedStack::Empty,
    );
}

fn assert_aba_cannot_restore_taken_stack(block: &str, container_slots: usize, has_result: bool) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);

    let mut b = FakeClient::connect(&mut srv, B);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(B, 1.5, 201.0, 0.5);
    for name in [A, B] {
        srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    }
    let out = srv.cmd(&format!("setblock 2 201 0 minecraft:{block}"));
    assert!(!out.contains("Failed"), "setblock {block}: {out}");
    a.place(&mut srv, CONTAINER, 1);
    b.place(&mut srv, CONTAINER, 1);
    a.barrier(&mut srv);
    b.barrier(&mut srv);
    assert_ne!(a.open_id, 0, "A opened {block}");
    assert_ne!(b.open_id, 0, "B opened {block}");
    let slot_count = container_slots + 36 + usize::from(has_result);
    assert_eq!(a.open_items.len(), slot_count, "{block} first viewer slot count");
    assert_eq!(b.open_items.len(), slot_count, "{block} second viewer slot count");

    srv.give(B, ITEM, COUNT);
    let flat = b.wait_inv_slot(&mut srv, ITEM);
    let source = player_slot(container_slots, flat);

    // B writes a full stack into the empty container. Its post-write snapshot
    // must become the full list; keeping the pre-write empty snapshot is the
    // stale-copy half of the ABA.
    // Run the whole ABA on the server thread without an intervening player
    // tick. B writes full, A takes it back to empty, then B clicks again while
    // its pre-write empty snapshot still equals the live list.
    let tick = srv.server.core.tick_count;
    click_on_server(&mut srv, B, source);
    click_on_server(&mut srv, B, 0);
    assert_eq!(item_total(&srv), COUNT, "B's placement conserves the stack");
    assert!(srv.player(B).inventory.carried.0.is_none(), "B placed its stack");

    click_on_server(&mut srv, A, 0);
    assert_eq!(item_total(&srv), COUNT, "A's pickup conserves the stack");
    assert_eq!(srv.player(A).inventory.carried.0.as_ref().map(|stack| stack.count), Some(COUNT), "A owns the stack");

    click_on_server(&mut srv, B, 0);
    assert_eq!(srv.server.core.tick_count, tick, "the ABA runs without a refresh tick");
    assert_eq!(item_total(&srv), COUNT, "{block}: stale ABA view restored a stack A already took");
    assert!(srv.player(B).inventory.carried.0.is_none(), "{block}: B cannot take A's stack again");

    a.close_menu(&mut srv);
    b.close_menu(&mut srv);
    a.barrier(&mut srv);
    b.barrier(&mut srv);
    assert_eq!(item_total(&srv), COUNT, "{block}: close conserves the stack");
    assert_eq!(srv.count_item(A, ITEM), COUNT, "A keeps the one original stack");
    assert_eq!(srv.count_item(B, ITEM), 0, "B has no duplicate");
}

#[test]
fn chest_aba_cannot_restore_taken_stack() {
    assert_aba_cannot_restore_taken_stack("chest", 27, false);
}

#[test]
fn barrel_aba_cannot_restore_taken_stack() {
    assert_aba_cannot_restore_taken_stack("barrel", 27, false);
}

#[test]
fn shulker_aba_cannot_restore_taken_stack() {
    assert_aba_cannot_restore_taken_stack("shulker_box", 27, false);
}

#[test]
fn hopper_aba_cannot_restore_taken_stack() {
    assert_aba_cannot_restore_taken_stack("hopper", 5, false);
}

#[test]
fn dispenser_aba_cannot_restore_taken_stack() {
    assert_aba_cannot_restore_taken_stack("dispenser", 9, false);
}

#[test]
fn dropper_aba_cannot_restore_taken_stack() {
    assert_aba_cannot_restore_taken_stack("dropper", 9, false);
}

#[test]
fn crafter_aba_cannot_restore_taken_stack() {
    assert_aba_cannot_restore_taken_stack("crafter", 9, true);
}

/// `/item replace block` writes the viewer's local and the block entity; the viewer's snapshot must
/// follow, or a later writer that restores the old content skips the refresh (`menus.rs`
/// `refresh_container`) and the stale local is flushed over it (`Slot`: vanilla slots
/// alias the live container).
fn assert_item_replace_keeps_snapshot(block: &str, container_slots: usize) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let out = srv.cmd(&format!("setblock 2 201 0 minecraft:{block}"));
    assert!(!out.contains("Failed"), "setblock {block}: {out}");
    a.place(&mut srv, CONTAINER, 1);
    a.barrier(&mut srv);
    assert_ne!(a.open_id, 0, "A opened {block}");
    assert_eq!(a.open_items.len(), container_slots + 36, "{block} slot count");

    let replace = |srv: &mut TestServer, item: &str, count: i32| {
        let out = srv.cmd(&format!("item replace block 2 201 0 container.0 with {item} {count}"));
        assert!(!out.contains("Could not") && !out.contains("Unknown"), "item replace {item}: {out}");
    };
    replace(&mut srv, ITEM, COUNT);
    // Tick refreshes the viewer's snapshot to the gold list.
    srv.tick_n(2);
    let gold_list = srv.server.overworld().world.block_entity(CONTAINER).cloned().expect("block entity");

    // The command moves the slot to stone; no refresh runs before the next writer.
    replace(&mut srv, "minecraft:stone", 1);
    // Another writer (a hopper pull, another viewer's flush, a plugin) restores the old content.
    srv.server.overworld_mut().world.set_block_entity(CONTAINER, gold_list);

    click_on_server(&mut srv, A, 0);
    let carried = srv.player(A).inventory.carried.0.clone();
    assert_eq!(
        carried.as_ref().map(|stack| (stack.item.name(), stack.count)),
        Some((ITEM, COUNT)),
        "{block}: the viewer must see the restored gold, not its stale /item replace stone",
    );
    let left = srv
        .server
        .overworld()
        .world
        .block_entity(CONTAINER)
        .map(|be| beichen_world::items_nbt::items_from_be(be, container_slots))
        .expect("block entity");
    assert!(left[0].is_empty(), "{block}: the container slot was emptied by the pickup, not duplicated");
    assert_eq!(srv.count_item(A, "minecraft:stone"), 0, "{block}: no stone appeared");
}

#[test]
fn item_replace_chest_snapshot_follows_locals() {
    assert_item_replace_keeps_snapshot("chest", 27);
}

#[test]
fn item_replace_barrel_snapshot_follows_locals() {
    assert_item_replace_keeps_snapshot("barrel", 27);
}

#[test]
fn item_replace_hopper_snapshot_follows_locals() {
    assert_item_replace_keeps_snapshot("hopper", 5);
}
