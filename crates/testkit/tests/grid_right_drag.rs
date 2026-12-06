//! A RIGHT-button drag across the player inventory's 2x2 crafting grid
//! (container 0) places one item per slot.
//!
//! Vanilla keeps the drag session (`quickcraftStatus`/`quickcraftType`/
//! `quickcraftSlots`) on the one persistent `InventoryMenu` (`Player`),
//! so each drag packet continues the previous one (`AbstractContainerMenu.doClick`,
//! ). Our container-0 menu is rebuilt per click, so the session was
//! lost between packets: the server dropped every drag, the client's predicted
//! grid stayed, and the server's corrections snapped the grid back.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "Drag";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "oak_log", 4);
    c.hold(&mut srv, "oak_log");
    c.sync(&mut srv, 8);
    (srv, c)
}

/// Wire slot of the first hotbar entry (slot 36 in the menu's numbering).
const HOTBAR0: i16 = 36;

/// The four 2x2 grid cells are wire slots 1..=4.
const GRID: [i16; 4] = [1, 2, 3, 4];

#[test]
fn a_right_drag_over_the_2x2_grid_places_one_item_per_slot() {
    let (mut srv, mut c) = boot();
    // Pick up the four logs (left click on the hotbar stack).
    c.click_honest(&mut srv, HOTBAR0);
    c.sync(&mut srv, 2);
    assert!(c.carried_name().is_some(), "the logs are on the cursor");

    c.clear_journal();
    c.right_drag_honest(&mut srv, &GRID);
    c.sync(&mut srv, 4);

    let grid = &srv.player(N).craft_grid;
    for (i, cell) in grid.iter().enumerate() {
        assert_eq!(
            cell.0.as_ref().map(|s| s.count),
            Some(1),
            "grid cell {i} must hold exactly one log after the right drag",
        );
    }
    assert_eq!(
        srv.player(N).inventory.carried.0.as_ref().map(|s| s.count).unwrap_or(0),
        0,
        "all four logs were placed, so the cursor is empty",
    );

    // The client's prediction was correct, so the server must not snap any of
    // it back: no set_slot for a grid cell, no cursor or full-content resync.
    let echoed: Vec<i16> = c
        .all::<wp::ContainerSetSlot>()
        .iter()
        .map(|p| p.slot)
        .filter(|s| GRID.contains(s))
        .collect();
    assert!(
        echoed.is_empty(),
        "a correct drag prediction must not be corrected back, got grid set_slot {echoed:?}",
    );
    assert_eq!(
        c.count(wp::SetCursorItem::ID),
        0,
        "the cursor was predicted correctly, it must not be resent",
    );
    assert_eq!(
        c.count(wp::ContainerSetContent::ID),
        0,
        "no full inventory resync after a correctly predicted drag",
    );
}
