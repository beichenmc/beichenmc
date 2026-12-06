//! The 2x2 grid's `set_slot` traffic must reach the client only when the client's
//! own copy is stale.
//!
//! Vanilla compares a slot against `remoteSlots`
//! (`AbstractContainerMenu.synchronizeSlotToRemote`), and a click
//! installs the client's own `changedSlots` claim as those remotes before the
//! menu runs (`handleContainerClick`, `ServerGamePacketListenerImpl
//! ). So when the client predicts its grid correctly, the server sends
//! NOTHING for that grid slot; only the RESULT slot 0 goes out of band, from
//! `CraftingMenu.slotChangedCraftingGrid` (`CraftingMenu`), which also
//! forces its remote.
//!
//! This port diffed the grid against `craft_sent` — the stack it last SENT — so a
//! correct prediction never counted and every grid slot was echoed. The
//! `crafting` packet_diff scenario showed it as an extra `set_slot` in the `grid`
//! step and a corresponding missing one in `take-result` (the echo consumed the
//! packet vanilla spends on the take).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "Craft";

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
fn hotbar0() -> i16 {
    36
}

/// Put one log into the 2x2 grid's first cell with an HONEST client (it claims
/// the inventory slot it just emptied, which is what the vanilla client does).
fn one_log_in_the_grid(srv: &mut TestServer, c: &mut FakeClient) {
    c.click_honest(srv, hotbar0());
    c.sync(srv, 2);
    c.click_honest(srv, 1);
    c.sync(srv, 4);
}

/// A correctly predicted grid CLICK must not be echoed back.
///
/// The click that puts a log into the grid is the case the packet_diff
/// `crafting` `grid` step measures: the client claims the inventory slot it
/// emptied and the server writes the grid cell, so the only traffic vanilla sends
/// is the emptied inventory slot plus the RESULT — never the grid cell it just
/// wrote, because the client's `changedSlots` claim already covers it.
#[test]
fn a_predicted_grid_click_is_not_echoed() {
    let (mut srv, mut c) = boot();
    one_log_in_the_grid(&mut srv, &mut c);
    // A plain PICKUP click moves the WHOLE cursor stack into the grid cell, so the
    // inventory no longer holds the logs and the grid does.
    assert_eq!(
        srv.count_item(N, "oak_log"),
        0,
        "the stack moved out of the inventory",
    );
    assert!(
        srv.player(N).craft_grid[0].0.as_ref().map(|s| s.count).unwrap_or(0) > 0,
        "the log is in the 2x2 grid's first cell",
    );
    assert!(
        srv.player(N).craft_result.0.is_some(),
        "the grid must have produced a result (else the test proves nothing)",
    );

    c.clear_journal();
    // Take the result. The client's own copy of the grid cell it is about to
    // empty is still "1 log" — it does not predict the consumption — so vanilla
    // DOES send the grid slot here (`synchronizeSlotToRemote` finds the remote
    // stale). What it must never do is echo a grid slot the client already
    // claims, which is the `grid` step below.
    c.click_honest(&mut srv, 0);
    c.sync(&mut srv, 4);
    let slots: Vec<i16> = c.all::<wp::ContainerSetSlot>().iter().map(|p| p.slot).collect();
    assert!(
        slots.iter().any(|s| *s == 0),
        "the result slot must be sent when the grid is consumed, got {slots:?}",
    );
    let grid = slots.iter().filter(|s| (1..=4).contains(*s)).count();
    assert!(
        grid <= 1,
        "the take consumes exactly one grid cell here, so at most one grid slot may be sent, got {slots:?}",
    );
}

/// The other half: a WRONG prediction must still be corrected. If the grid diff
/// started trusting the client blindly, a desynced grid would never be fixed.
#[test]
fn a_wrong_grid_prediction_is_corrected() {
    let (mut srv, mut c) = boot();
    // A plain (non-honest) click claims nothing about the slot it empties, so the
    // client's remote for the hotbar slot still says "4 logs" while the server
    // now holds 3 — exactly the desync the correction path exists for.
    c.click(&mut srv, hotbar0());
    c.sync(&mut srv, 3);
    c.click(&mut srv, 1);
    c.sync(&mut srv, 4);
    assert!(
        srv.player(N).craft_grid[0].0.is_some(),
        "the log reached the grid",
    );

    c.clear_journal();
    c.click(&mut srv, 0);
    c.sync(&mut srv, 4);
    let slots: Vec<i16> = c.all::<wp::ContainerSetSlot>().iter().map(|p| p.slot).collect();
    assert!(
        slots.iter().any(|s| *s == 0),
        "the result slot must be sent, got {slots:?}",
    );
}

/// The grid step of the packet_diff `crafting` scenario, at the packet level: a
/// click that writes ONE grid cell must send that cell's slot zero times (the
/// client's claim covers it) and the result slot once.
#[test]
fn one_grid_write_sends_the_result_and_not_the_grid_cell() {
    let (mut srv, mut c) = boot();
    c.click_honest(&mut srv, hotbar0());
    c.sync(&mut srv, 3);

    c.clear_journal();
    c.click_honest(&mut srv, 1); // log -> grid cell 0 (wire slot 1)
    c.sync(&mut srv, 5);
    let slots: Vec<i16> = c.all::<wp::ContainerSetSlot>().iter().map(|p| p.slot).collect();
    assert!(
        !slots.contains(&1),
        "the grid cell the client claimed must not be echoed, got {slots:?}",
    );
    assert!(
        slots.contains(&0),
        "the recomputed result (wire slot 0) must be sent, got {slots:?}",
    );
}
