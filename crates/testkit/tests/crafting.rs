//! P9 regression: 2x2 crafting grid (InventoryMenu slots 1..4) + result
//! slot 0 (`CraftingMenu.slotChangedCraftingGrid`, CraftingMenu;
//! `InventoryMenu.removed`, InventoryMenu).
//!
//! The human's report: placing oak logs into the 2x2 grid ate the logs —
//! the grid never echoed back and no result appeared, and closing the
//! inventory lost the items. Root causes fixed alongside:
//! 1. `refresh_crafting_result` read `locals[0..4]` (result slot + first
//!    three grid cells) instead of the grid `locals[1..5]` — an item in the
//!    last grid cell (or any shaped layout touching it) never matched.
//! 2. `broadcast_inventory` only sent inv-backed dirty flats, never the
//!    locals-backed result/grid slots — the client never saw the result.
//! 3. Closing container 0 dropped the persisted grid instead of returning
//!    it to the inventory (`InventoryMenu.removed` parity).

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Craft";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.cmd(&format!("clear {N}"));
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Oak log in grid slot 1 → result slot 0 shows 4 planks; taking the result
/// consumes one log and yields the planks.
#[test]
fn log_to_planks_shows_result_and_takes() {
    let (mut srv, mut c) = boot();
    srv.give(N, "oak_log", 30);
    c.until(&mut srv, "logs in the mirror", 3000, |c| c.inv_slot("oak_log").is_some());
    let src = c.inv_slot("oak_log").expect("logs in inv") as i16;
    // PICKUP the logs, PICKUP grid slot 1 (place whole stack).
    c.click(&mut srv, src);
    assert!(c.carried_name().is_some(), "carried logs after pickup");
    c.click(&mut srv, 1);
    assert_eq!(c.carried.0, None, "placed whole stack into grid slot 1");
    // Grid echoed back + result computed server-side.
    let grid = c.inv[1].0.as_ref().expect("grid slot 1 echoed");
    assert_eq!(grid.item.name(), "minecraft:oak_log");
    assert_eq!(grid.count, 30);
    let result = c.inv[0].0.as_ref().expect("result slot 0 shows planks");
    assert_eq!(result.item.name(), "minecraft:oak_planks");
    assert_eq!(result.count, 4);
    // Take the result: one log consumed, planks on the cursor.
    c.click(&mut srv, 0);
    assert_eq!(c.carried_name(), Some("minecraft:oak_planks"));
    assert_eq!(c.carried.0.as_ref().map(|s| s.count), Some(4));
    assert_eq!(c.inv[1].0.as_ref().map(|s| s.count), Some(29));
}

/// Vanilla sends the result slot explicitly on EVERY grid change
/// (`CraftingMenu.slotChangedCraftingGrid` ends with
/// `menu.setRemoteSlot(0, result); connection.send(new
/// ClientboundContainerSetSlotPacket(menu.containerId,
/// menu.incrementStateId(), 0, result))`, CraftingMenu) — even
/// when the result is unchanged. Taking one of 30 logs refills the SAME
/// 4 planks, so a diff-only sync sends nothing and the client (mineflayer
/// `clickWindow` → `waitForWindowUpdate`) waits forever on `updateSlot`.
#[test]
fn same_result_take_sends_slot_zero() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let (mut srv, mut c) = boot();
    srv.give(N, "oak_log", 30);
    c.until(&mut srv, "logs in the mirror", 3000, |c| c.inv_slot("oak_log").is_some());
    let src = c.inv_slot("oak_log").expect("logs in inv") as i16;
    c.click(&mut srv, src);
    c.click(&mut srv, 1);
    assert_eq!(
        c.inv[0].0.as_ref().map(|s| (s.item.name(), s.count)),
        Some(("minecraft:oak_planks", 4)),
        "result after placing the logs"
    );
    let slot0 = |c: &FakeClient| -> Vec<wp::ContainerSetSlot> {
        c.all::<wp::ContainerSetSlot>()
            .into_iter()
            .filter(|p| p.container_id == 0 && p.slot == 0)
            .collect()
    };
    let before = slot0(&c);
    assert_eq!(before.len(), 1, "the grid placement sends slot 0 once");
    let state_before = srv.player(N).inventory.state_id;
    // Take: one log consumed, the result refills to the identical 4 planks.
    c.click(&mut srv, 0);
    assert_eq!(c.carried_name(), Some("minecraft:oak_planks"));
    assert_eq!(c.inv[1].0.as_ref().map(|s| s.count), Some(29));
    let after = slot0(&c);
    assert_eq!(
        after.len(),
        before.len() + 1,
        "a same-result take must still send slot 0 (CraftingMenu)"
    );
    let last = after.last().expect("slot-0 send");
    assert_eq!(
        last.stack.0.as_ref().map(|s| (s.item.name(), s.count)),
        Some(("minecraft:oak_planks", 4)),
        "the explicit send carries the refilled result"
    );
    assert_eq!(
        last.state_id,
        (state_before + 1) & 32767,
        "the send takes the next menu state id (incrementStateId)"
    );
}

/// Shift-clicking the result crafts repeatedly in ONE click: vanilla
/// `AbstractContainerMenu.doClick` QUICK_MOVE
/// (AbstractContainerMenu) loops
/// `clicked = quickMoveStack(...); while (!clicked.isEmpty() &&
/// isSameItem(slot.getItem(), clicked)) clicked = quickMoveStack(...)` —
/// the result refills after each take (`CraftingMenu.slotsChanged` →
/// `slotChangedCraftingGrid`, CraftingMenu), so 30 logs →
/// 120 planks (inventory space permitting) in one shift-click.
#[test]
fn shift_click_result_crafts_repeat() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("clear {N}"));
    c.sync(&mut srv, 4);
    srv.give(N, "oak_log", 30);
    c.until(&mut srv, "logs in the mirror", 3000, |c| c.inv_count("oak_log") == 30);
    // Clear everything ELSE so the expected count is exact: keep one oak_log
    // stack in the inventory, clear the rest via container 0 clicks.
    // (Simpler: count planks + remaining logs; the sum must equal 30 logs.)
    let src = c.inv_slot("oak_log").expect("logs in inv") as i16;
    c.click(&mut srv, src);
    c.click(&mut srv, 1);
    assert!(c.inv[0].0.is_some(), "result present before shift-click");
    c.shift_click(&mut srv, 0);
    // All 30 logs consumed into 30 x 4 = 120 planks; the grid is empty and
    // the result slot is empty (nothing left to refill from). The mirror
    // moves when the server's echoes land — wait for the end state instead
    // of assuming two ticks cover the socket ferry (same pattern as
    // `table_shift_click_crafts_repeat`).
    c.until(&mut srv, "one shift-click crafts all 30", 3000, |c| {
        c.inv_count("oak_planks") == 120
            && c.inv_count("oak_log") == 0
            && c.inv[1].0.is_none()
            && c.inv[0].0.is_none()
    });
    assert_eq!(c.inv_count("oak_planks"), 120, "one shift-click crafts all 30 logs");
    assert_eq!(c.inv_count("oak_log"), 0, "all logs consumed");
    assert!(c.inv[1].0.is_none(), "grid empty after repeat craft");
    assert!(c.inv[0].0.is_none(), "result empty after repeat craft");
}

/// Placing then taking back the grid item without crafting keeps it;
//  closing the inventory (container 0) returns grid items to the inventory.
#[test]
fn close_returns_grid_items() {
    let (mut srv, mut c) = boot();
    srv.give(N, "oak_log", 5);
    c.until(&mut srv, "logs in the mirror", 3000, |c| c.inv_slot("oak_log").is_some());
    let src = c.inv_slot("oak_log").expect("logs in inv") as i16;
    c.click(&mut srv, src);
    c.click(&mut srv, 2);
    c.until(&mut srv, "grid 2 holds the logs", 3000, |c| {
        c.inv[2].0.as_ref().map(|s| s.count) == Some(5)
    });
    // Close container 0 → grid contents return to the inventory.
    use mc_protocol::packets::play_serverbound as sb;
    c.send(sb::ContainerClose::ID, &sb::ContainerClose { container_id: 0 });
    c.until(&mut srv, "grid logs return on close", 3000, |c| {
        c.inv_count("oak_log") == 5 && c.inv[2].0.is_none() && c.inv[0].0.is_none()
    });
}
/// Crafting-table helpers: table at (1, 201, 0); the player stands next to
/// it on the stone floor. Menu wire order is result 0, 3x3 grid 1..9, then
/// the 36 player slots (`CraftingMenu`, CraftingMenu).
use mc_data::math::BlockPos;
const TABLE: BlockPos = BlockPos::new(1, 201, 0);

/// Menu wire index of a flat inventory slot (crafting locals 0..9, then
/// `add_player_slots` maps flat 9..44 → menu 10..45, i.e. menu = flat + 1).
fn table_menu_idx(flat: i16) -> i16 {
    flat + 1
}

/// Boot + platform + crafting table, player beside it, right-click to open.
fn open_table(srv: &mut TestServer, c: &mut FakeClient) {
    srv.cmd("setblock 1 201 0 minecraft:crafting_table");
    c.sync(srv, 3);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut *srv, 3);
    c.place(&mut *srv, TABLE, 1);
    c.until(&mut *srv, "crafting menu", 3000, |c| c.open_id != 0 && !c.open_items.is_empty());
    let want_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:crafting");
    assert_eq!(Some(c.open_type), want_type, "OpenScreen menu type");
}

/// Place one `item` stack (currently in the flat inventory) into crafting
/// grid menu `slot` (1..9).
fn place_grid(srv: &mut TestServer, c: &mut FakeClient, item: &str, slot: i16) {
    let flat = c.wait_inv_slot(srv, item);
    c.click_open(&mut *srv, table_menu_idx(flat));
    c.click_open(&mut *srv, slot);
    // The mirror moves when the server's slot echo lands, not after a fixed
    // number of ticks (the socket ferry needs real time under load) — wait
    // for the state, tick-bounded.
    let want = format!("minecraft:{item}");
    c.until(&mut *srv, "grid placement", 3000, |c| {
        c.open_slot_name(slot as usize) == Some(want.as_str())
    });
}

#[test]
fn table_opens_crafting_menu() {
    let (mut srv, mut c) = boot();
    open_table(&mut srv, &mut c);
    assert_eq!(c.open_items.len(), 46, "1 result + 9 grid + 36 player slots");
}

/// Sticks + planks in the 3x3 grid → wooden pickaxe shaped recipe
/// (`minecraft:wooden_pickaxe`: `XXX / " # " / " # "` with
/// `#minecraft:wooden_tool_materials` + sticks); taking the result consumes
/// one per grid cell.
#[test]
fn table_shaped_pickaxe() {
    let (mut srv, mut c) = boot();
    open_table(&mut srv, &mut c);
    srv.give(N, "oak_planks", 3);
    srv.give(N, "stick", 2);
    c.sync(&mut srv, 6);
    place_grid(&mut srv, &mut c, "oak_planks", 1);
    c.click_open(&mut srv, 1); // pick the stack back up for single placement
    for slot in [1i16, 2, 3] {
        c.click_raw_open_single(&mut srv, slot);
    }
    place_grid(&mut srv, &mut c, "stick", 5);
    c.click_open(&mut srv, 5); // pick whole stick stack back up
    c.click_raw_open_single(&mut srv, 5);
    c.click_raw_open_single(&mut srv, 8);
    assert_eq!(
        c.open_slot_name(0),
        Some("minecraft:wooden_pickaxe"),
        "pickaxe result"
    );
    c.click_open(&mut srv, 0);
    assert_eq!(c.carried_name(), Some("minecraft:wooden_pickaxe"), "pickaxe taken");
    c.close_menu(&mut srv);
    assert_eq!(c.inv_count("oak_planks"), 0, "planks consumed");
    assert_eq!(c.inv_count("stick"), 0, "sticks consumed");
}

/// Shift-clicking the table result also crafts repeatedly in one click
/// (same `doClick` repeat loop over the 3x3 grid).
#[test]
fn table_shift_click_crafts_repeat() {
    let (mut srv, mut c) = boot();
    open_table(&mut srv, &mut c);
    // Sticks: 2 planks (vertical column) → 4 sticks per craft. Place 8 in
    // grid 1 and 8 in grid 4 → 8 stick crafts in one shift-click.
    srv.give(N, "oak_planks", 16);
    c.sync(&mut srv, 6);
    place_grid(&mut srv, &mut c, "oak_planks", 1);
    c.click_open(&mut srv, 1); // pick the 16 back up
    c.click_open(&mut srv, 1); // place all 16 into grid 1
    c.right_click_open(&mut srv, 1); // pick up half (8) with right-click
    c.click_open(&mut srv, 4); // place 8 into grid 4
    c.until(&mut srv, "stick result for 2-plank column", 3000, |c| {
        c.open_slot_name(0) == Some("minecraft:stick")
    });
    c.shift_click_open(&mut srv, 0);
    // 8 crafts x 4 sticks = 32 sticks; planks fully consumed. The mirror
    // moves when the server's echoes land — wait for the end state instead
    // of assuming a fixed tick count covers the socket ferry.
    c.until(&mut srv, "one shift-click crafts all 8", 3000, |c| {
        c.inv_count("stick") == 32 && c.inv_count("oak_planks") == 0 && c.open_slot_name(0).is_none()
    });
}

/// Close-with-items-in-grid returns the grid (not the virtual result) to
/// the inventory (`CraftingMenu.removed` → `clearContainer(craftSlots)`,
/// CraftingMenu).
#[test]
fn table_close_returns_grid_not_result() {
    let (mut srv, mut c) = boot();
    open_table(&mut srv, &mut c);
    srv.give(N, "oak_planks", 5);
    c.sync(&mut srv, 6);
    place_grid(&mut srv, &mut c, "oak_planks", 1);
    c.until(&mut srv, "stick result visible", 3000, |c| c.open_slot_name(0).is_some());
    c.close_menu(&mut srv);
    c.until(&mut srv, "grid planks return on close", 3000, |c| {
        c.inv_count("oak_planks") == 5 && c.inv_count("stick") == 0 && c.inv[0].0.is_none()
    });
}

/// Container 0 must send `SetCursorItem` only when the client's copy differs
/// (`synchronizeCarriedToRemote`, AbstractContainerMenu). Re-sending
/// it unconditionally re-asserts a stack the client has already placed, and the
/// client redraws it in the slot it came from — playtest row 5's ghost item,
/// which only reproduces for container 0 because a crafting table (container
/// >= 1) already took the diffing path in `broadcast_open_menu`.
#[test]
fn container_zero_sends_the_cursor_only_when_it_changes() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let (mut srv, mut c) = boot();
    srv.give(N, "oak_log", 4);
    c.until(&mut srv, "logs in the mirror", 3000, |c| c.inv_slot("oak_log").is_some());
    let src = c.inv_slot("oak_log").expect("logs in inv") as i16;

    // The journal spans the whole session (login, give, syncs), so count from
    // a baseline taken right before the clicks.
    let base = c.all::<wp::SetCursorItem>().len();

    // PICKUP: the client's own prediction is honest, so vanilla answers this
    // click with NOTHING (`broadcastChanges` finds every remote matching).
    c.click_honest(&mut srv, src);
    assert_eq!(
        c.all::<wp::SetCursorItem>().len(),
        base,
        "a correctly predicted pickup needs no cursor packet (vanilla sends none)"
    );

    // PLACE into grid slot 1: still the client's own prediction.
    c.click_honest(&mut srv, 1);
    assert_eq!(
        c.all::<wp::SetCursorItem>().len(),
        base,
        "a correctly predicted place needs no cursor packet"
    );
    assert_eq!(
        c.inv[1].0.as_ref().map(|s| s.count),
        Some(4),
        "the grid slot really holds the logs"
    );
    assert_eq!(c.carried_name(), None, "and the cursor is empty again");
}

/// A click the client predicted WRONG must still be corrected: the server
/// sends the slot and the cursor. This is the other half of the diff rule — a
/// silent pass on every click would be just as wrong as a packet on every one.
#[test]
fn container_zero_corrects_a_wrong_prediction() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let (mut srv, mut c) = boot();
    srv.give(N, "oak_log", 4);
    c.until(&mut srv, "logs in the mirror", 3000, |c| c.inv_slot("oak_log").is_some());
    let src = c.inv_slot("oak_log").expect("logs in inv") as i16;

    // Claim the clicked slot keeps its stack (a wrong prediction: a PICKUP
    // empties it) and that the cursor is unchanged.
    let state = c.inv_state_id;
    let cursor_base = c.all::<wp::SetCursorItem>().len();
    let honest = c.inv[src as usize].clone();
    let hashed = |s: &mc_protocol::item::Slot| -> mc_protocol::item::HashedStack {
        match &s.0 {
            None => mc_protocol::item::HashedStack::Empty,
            Some(st) => mc_protocol::item::HashedStack::Item(mc_protocol::item::ActualHashedStack {
                item: st.item.0 as i32,
                count: st.count,
                patch: Default::default(),
            }),
        }
    };
    c.send(
        mc_protocol::packets::play_serverbound::ContainerClick::ID,
        &mc_protocol::packets::play_serverbound::ContainerClick {
            container_id: 0,
            state_id: state,
            slot_num: src,
            button_num: 0,
            container_input: 0,
            changed_slots: vec![(src as i32, hashed(&honest))],
            carried_item: mc_protocol::item::HashedStack::Empty,
        },
    );
    c.barrier(&mut srv);

    let slots = c.all::<wp::ContainerSetSlot>();
    assert!(
        slots.iter().any(|p| p.container_id == 0 && p.slot == src && p.stack.0.is_none()),
        "the emptied slot must be corrected: {slots:?}"
    );
    assert!(
        c.all::<wp::SetCursorItem>()[cursor_base..].iter().any(|p| p.contents.0.is_some()),
        "the cursor the client denied must be sent"
    );
}

/// Four bricks in the diamond of the 3x3 grid make a decorated pot (`DecoratedPotRecipe`, back/left/right/front from
/// `#minecraft:decorated_pot_ingredients`). Its `pot_decorations` are four bricks, which equal the item's prototype,
/// so the taken pot is the plain `decorated_pot` (the oracle's `ItemStack.CODEC` prints no components).
#[test]
fn table_four_bricks_make_a_decorated_pot() {
    let (mut srv, mut c) = boot();
    open_table(&mut srv, &mut c);
    srv.give(N, "brick", 4);
    c.sync(&mut srv, 6);
    place_grid(&mut srv, &mut c, "brick", 2);
    c.click_open(&mut srv, 2); // pick the whole stack back up for single placement
    for slot in [4i16, 6, 8, 2] {
        c.click_raw_open_single(&mut srv, slot);
    }
    assert_eq!(c.open_slot_name(0), Some("minecraft:decorated_pot"), "pot result");
    c.click_open(&mut srv, 0);
    assert_eq!(c.carried_name(), Some("minecraft:decorated_pot"), "pot taken");
    c.close_menu(&mut srv);
    assert_eq!(c.inv_count("decorated_pot"), 1, "one pot");
    assert_eq!(c.inv_count("brick"), 0, "bricks consumed");
}

/// Fill grid `cells` with `item` from one stack: the whole stack goes into the first cell, is picked up again, and
/// one is right-clicked into each cell (the pattern of `table_four_bricks_make_a_decorated_pot`).
fn fill_cells(srv: &mut TestServer, c: &mut FakeClient, item: &str, cells: &[i16]) {
    place_grid(srv, c, item, cells[0]);
    if cells.len() > 1 {
        c.click_open(srv, cells[0]);
        for &cell in cells {
            c.click_raw_open_single(srv, cell);
        }
    }
}

/// Cake (`minecraft:cake`: `AAA / BEB / CCC`, A milk bucket, B sugar, C wheat, E egg) in the 3x3 grid. Taking it runs
/// `ResultSlot.onTake` (`ResultSlot`): every filled cell loses one item (`removeItem`, one grid write each),
/// and each milk bucket cell gets its bucket remainder back (`setItem`, a second write each). That is 3 x 2 + 2 + 1 + 3
/// = 12 writes, and vanilla sends slot 0 once per write (`CraftingMenu.slotChangedCraftingGrid`, CraftingMenu),
/// the empty results between them included.
#[test]
fn table_cake_take_sends_the_result_once_per_grid_write() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let (mut srv, mut c) = boot();
    open_table(&mut srv, &mut c);
    srv.give(N, "milk_bucket", 3);
    srv.give(N, "sugar", 2);
    srv.give(N, "egg", 1);
    srv.give(N, "wheat", 3);
    c.sync(&mut srv, 6);
    // Milk buckets do not stack (max stack 1), so each one is placed on its own.
    for cell in [1i16, 2, 3] {
        place_grid(&mut srv, &mut c, "milk_bucket", cell);
    }
    fill_cells(&mut srv, &mut c, "sugar", &[4, 6]);
    fill_cells(&mut srv, &mut c, "egg", &[5]);
    fill_cells(&mut srv, &mut c, "wheat", &[7, 8, 9]);
    assert_eq!(c.open_slot_name(0), Some("minecraft:cake"), "cake result");
    c.clear_journal();
    c.click_open(&mut srv, 0);
    c.sync(&mut srv, 5);
    assert_eq!(c.carried_name(), Some("minecraft:cake"), "cake taken");
    let open = c.open_id;
    let result_sends = c
        .all::<wp::ContainerSetSlot>()
        .iter()
        .filter(|p| p.container_id == open && p.slot == 0)
        .count();
    assert_eq!(result_sends, 12, "one slot-0 send per grid write of the take (12 writes)");
}

/// Paper and gunpowder make three firework rockets (`FireworkRocketRecipe`: one fuel gives flight duration 1, which
/// is the rocket prototype's own value, so the rockets carry no `fireworks` patch).
#[test]
fn table_paper_and_gunpowder_make_firework_rockets() {
    let (mut srv, mut c) = boot();
    open_table(&mut srv, &mut c);
    srv.give(N, "paper", 1);
    srv.give(N, "gunpowder", 1);
    c.sync(&mut srv, 6);
    place_grid(&mut srv, &mut c, "paper", 1);
    place_grid(&mut srv, &mut c, "gunpowder", 2);
    assert_eq!(c.open_slot_name(0), Some("minecraft:firework_rocket"), "rocket result");
    c.click_open(&mut srv, 0);
    assert_eq!(c.carried_name(), Some("minecraft:firework_rocket"), "rocket taken");
    c.close_menu(&mut srv);
    assert_eq!(c.inv_count("firework_rocket"), 3, "one fuel makes three rockets");
}

/// An EMPTY crafting-table result after a grid write is sent exactly once.
///
/// Vanilla sends one `ContainerSetSlot` for slot 0 per grid write (`CraftingMenu.slotChangedCraftingGrid`,
/// CraftingMenu), and `setRemoteSlot(0, result)` forces the remote even when the result is EMPTY
/// (AbstractContainerMenu), so the following `broadcastChanges` diff stays silent. The open-menu
/// flush used to reset an empty result's remote to `Unknown`, which matches nothing, so the diff re-sent slot 0:
/// two result packets for one stone placed in the grid.
#[test]
fn empty_table_result_after_a_grid_write_is_sent_once() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let (mut srv, mut c) = boot();
    srv.give(N, "stone", 1);
    c.sync(&mut srv, 4);
    open_table(&mut srv, &mut c);
    let flat = c.wait_inv_slot(&mut srv, "stone");
    c.click_open(&mut srv, table_menu_idx(flat));
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.click_open(&mut srv, 1); // one stone into grid cell 1: no recipe, so the result stays empty
    c.sync(&mut srv, 5);
    let open = c.open_id;
    let result_sends = c
        .all::<wp::ContainerSetSlot>()
        .iter()
        .filter(|p| p.container_id == open && p.slot == 0)
        .count();
    assert_eq!(result_sends, 1, "one grid write sends the empty result once");
}

/// `ServerPlayer.openMenu` → `closeContainer` (`ServerPlayer`): a crafting table opened over an open chest
/// closes the chest first, with a `ContainerClose` for the chest's window before the table's `OpenScreen`.
#[test]
fn opening_a_crafting_table_closes_an_open_chest_with_a_close_packet() {
    use mc_data::math::BlockPos;
    use mc_protocol::packets::play_clientbound_world as wp;
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 3 201 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    c.sync(&mut srv, 4);
    c.place(&mut srv, BlockPos::new(3, 201, 0), 1);
    c.sync(&mut srv, 4);
    let chest = c.open_id;
    assert!(chest != 0, "the chest GUI must open");
    c.clear_journal();
    open_table(&mut srv, &mut c);
    let closes: Vec<i32> = c.all::<wp::ContainerClose>().iter().map(|p| p.container_id).collect();
    assert_eq!(closes, vec![chest], "the chest window gets one ContainerClose before the table opens");
}

/// `Player.remove` → `InventoryMenu.removed` → `clearContainer(craftSlots)` (`InventoryMenu`): the 2x2 grid of a
/// dead player drops at the respawn (`dropOrPlaceInInventory`, `AbstractContainerMenu`), keepInventory or not.
#[test]
fn a_death_drops_the_crafting_grid_at_the_respawn() {
    let (mut srv, mut c) = boot();
    srv.cmd("gamerule immediate_respawn true");
    srv.give(N, "oak_log", 5);
    c.until(&mut srv, "logs in the mirror", 3000, |c| c.inv_slot("oak_log").is_some());
    let src = c.inv_slot("oak_log").expect("logs in inv") as i16;
    c.click(&mut srv, src);
    c.click(&mut srv, 2);
    c.until(&mut srv, "grid 2 holds the logs", 3000, |c| c.inv[2].0.as_ref().map(|s| s.count) == Some(5));

    srv.cmd("kill Craft");
    srv.tick_n(4);
    c.sync(&mut srv, 4);

    let dropped: i32 = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Item { stack, .. } if stack.item.name() == "minecraft:oak_log" => {
                Some(stack.count as i32)
            }
            _ => None,
        })
        .sum();
    assert_eq!(dropped, 5, "the grid's logs drop at the death");
    assert!(
        srv.server.players.players.values().all(|p| p.craft_grid.iter().all(|s| s.0.is_none())),
        "the respawned player has no grid items",
    );
}
