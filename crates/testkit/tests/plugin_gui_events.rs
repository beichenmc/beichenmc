//! R94 — the GUI kind and grid in `gui-click` and `menu-close`, against the
//! REAL server (not the host fake), driven through the `probe` guest.
//!
//! The probe opens a plain `gui.open` GUI (`guiopen`), a `gui.open-free`
//! holder with one item (`guifree`) and a `gui.open-team-inventory` holder
//! (`teamgui`), records the last `gui-click`/`menu-close` it received
//! (`guiinfo`), and the tests assert the kind and the free grid the host
//! built from the player's open menu.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "GuiBot";
const CHEST: BlockPos = BlockPos::new(2, 201, 0);
/// Container-0 wire slot 9: the first main-inventory row slot, empty after
/// [`boot`] (no `give` puts anything there).
const EMPTY: i16 = 9;

/// Whether the `probe` guest was built. `xtask gate`'s `plugins` step builds
/// it; `xtask precheck` (and a bare `cargo test`) do not — so these tests skip
/// rather than fail there. `BEICHEN_REQUIRE_PLUGIN_WASM=1` turns the skip
/// into a failure for a run that must not silently pass.
fn probe_wasm() -> Option<std::path::PathBuf> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .map(|p| target.join(p).join("probe.wasm"))
        .find(|p| p.is_file())
}

/// Boot the `probe` profile and connect a player. `None` when the guest is
/// not built.
fn boot() -> Option<(TestServer, FakeClient)> {
    let wasm = match probe_wasm() {
        Some(p) => p,
        None => {
            assert!(
                std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
                "the probe guest is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
                 (cd plugins && cargo build --release -p probe)"
            );
            eprintln!("skipping: plugins/target/wasm32-wasip2/{{release,debug}}/probe.wasm absent");
            return None;
        }
    };
    let _ = wasm;
    let mut srv = TestServer::with_profile("probe").expect("boot the probe profile");
    // Load the staged guest: `TestServer` boots the server, the binary path
    // runs `plugins::install` itself.
    beichen_server::plugins::install(&mut srv.server);
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    Some((srv, c))
}

/// Run `probe <args>` as the player and hand back the reply line containing
/// `expect`. The probe's GUI commands act on the sender's player, so they run
/// through the client, not the console.
fn probe(c: &mut FakeClient, srv: &mut TestServer, args: &str, expect: &str) -> String {
    let before = c.chat.len();
    c.command(srv, &format!("probe {args}"));
    c.until(srv, expect, 400, |c| {
        c.chat.iter().skip(before).any(|(_, m)| m.contains(expect))
    });
    c.chat
        .iter()
        .skip(before)
        .rev()
        .find(|(_, m)| m.contains(expect))
        .map(|(_, m)| m.clone())
        .unwrap_or_default()
}

#[test]
fn damage_receipts_distinguish_absorption_suppressed_hits_and_nested_health_loss() {
    let Some((mut srv, mut c)) = boot() else { return };
    srv.cmd("gamerule natural_health_regeneration false");
    let before = srv.health(N);
    srv.player_mut(N).absorption = 2.0;
    srv.cmd(&format!("damage {N} 2"));
    srv.cmd(&format!("damage {N} 1"));
    assert_eq!(srv.health(N), before);
    probe(&mut c, &mut srv, "receipt", "receipts=1 hp=0 absorbed=2");
    c.sync(&mut srv, 21);
    probe(&mut c, &mut srv, "nestedhit", "nested hit issued");
    assert_eq!(srv.health(N), before - 1.0);
    probe(&mut c, &mut srv, "receipt", "receipts=2 hp=1 absorbed=2");
}

/// The open-menu wire slot of the player-inventory flat `flat` (9..44, the
/// layout `addStandardInventorySlots` appends: main rows then hotbar).
fn open_slot_of_flat(c: &FakeClient, flat: usize) -> i16 {
    let start = c.open_items.len() - 36;
    (start + (flat - 9)) as i16
}

/// A click in a `gui.open` GUI reports `simple` and no items, and closing it
/// reports the same.
#[test]
fn a_simple_gui_click_and_close_report_simple_and_no_items() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    let out = probe(&mut c, &mut srv, "guiopen 3", "guiopen=ok");
    assert!(out.contains("guiopen=ok"), "the simple GUI opened: {out}");
    c.sync(&mut srv, 3);
    assert!(c.open_id != 0, "the simple GUI is open");

    c.click_open(&mut srv, 0);
    let out = probe(&mut c, &mut srv, "guiinfo", "guiinfo");
    assert!(
        out.contains("click=simple,0,-1"),
        "the click is simple with no items: {out}"
    );

    c.close_menu(&mut srv);
    let out = probe(&mut c, &mut srv, "guiinfo", "guiinfo");
    assert!(
        out.contains("close=simple,0,-1"),
        "the close is simple with no items: {out}"
    );
}

#[test]
fn an_unanswered_display_click_cannot_move_its_icon() {
    let Some((mut srv, mut c)) = boot() else { return };
    probe(&mut c, &mut srv, "guiopen 3 icon", "guiopen=ok");
    c.until(&mut srv, "display icon", 400, |c| c.open_slot_name(0) == Some("minecraft:diamond"));
    c.click_open(&mut srv, 0);
    c.shift_click_open(&mut srv, 0);
    c.barrier(&mut srv);
    assert_eq!(c.open_slot_name(0), Some("minecraft:diamond"));
    assert!(c.carried_name().is_none());
    assert_eq!(srv.count_item(N, "minecraft:diamond"), 0);
}

#[test]
fn replacing_a_free_gui_delivers_its_removed_grid() {
    let Some((mut srv, mut c)) = boot() else { return };
    probe(&mut c, &mut srv, "guifree 3", "guifree=ok");
    c.until(&mut srv, "free grid", 400, |c| c.open_slot_name(0) == Some("minecraft:diamond"));
    let old = c.open_id;
    probe(&mut c, &mut srv, "guiopen 3", "guiopen=ok");
    c.until(&mut srv, "replacement display", 400, |c| c.open_id != 0 && c.open_id != old);
    let out = probe(&mut c, &mut srv, "guiinfo", "guiinfo");
    assert!(out.contains("close=free,1,0"), "the owner receives the removed free grid: {out}");
    c.close_menu(&mut srv);
    let out = probe(&mut c, &mut srv, "guiinfo", "guiinfo");
    assert!(out.contains("close=simple,0,-1"), "Esc closes the new instance: {out}");
}

/// A click in a `gui.open-free` GUI after the client put an item in the grid
/// reports `free` with the grid's non-empty slots, and closing it reports the
/// same grid.
#[test]
fn a_free_gui_click_and_close_report_free_and_the_grid() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    let out = probe(&mut c, &mut srv, "guifree 3", "guifree=ok");
    assert!(out.contains("guifree=ok"), "the free GUI opened: {out}");
    c.sync(&mut srv, 3);
    assert!(c.open_id != 0, "the free GUI is open");
    assert_eq!(
        c.open_slot_name(0),
        Some("minecraft:diamond"),
        "the free GUI opens with one item at slot 0"
    );

    // The client puts a stone in the grid: it takes slot 1, the first free
    // slot after the diamond.
    srv.give(N, "stone", 1);
    c.sync(&mut srv, 3);
    let flat = c.wait_inv_slot(&mut srv, "stone") as usize;
    c.shift_click_open(&mut srv, open_slot_of_flat(&c, flat));
    c.until(&mut srv, "stone in the grid", 400, |c| {
        c.open_slot_name(1) == Some("minecraft:stone")
    });

    // The click carries both non-empty slots; the first is the diamond at 0.
    // Slot 2 is empty, so the click engine moves nothing and the close below
    // sees the same grid.
    c.click_open(&mut srv, 2);
    let out = probe(&mut c, &mut srv, "guiinfo", "guiinfo");
    assert!(
        out.contains("click=free,2,0"),
        "the click is free with both slots, the first at 0: {out}"
    );

    // Closing carries the same grid.
    c.close_menu(&mut srv);
    let out = probe(&mut c, &mut srv, "guiinfo", "guiinfo");
    assert!(
        out.contains("close=free,2,0"),
        "the close is free with both slots, the first at 0: {out}"
    );
}

/// Closing a vanilla chest reports `other` with no items: the menu was not
/// opened through the plugin GUI calls, so the host sends the empty grid.
#[test]
fn closing_a_vanilla_chest_reports_other_and_no_items() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    srv.cmd("setblock 2 201 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    c.sync(&mut srv, 4);
    c.place(&mut srv, CHEST, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the chest GUI is open");

    c.close_menu(&mut srv);
    let out = probe(&mut c, &mut srv, "guiinfo", "guiinfo");
    assert!(
        out.contains("close=other,0,-1"),
        "a vanilla chest close is other with no items: {out}"
    );
}

/// Closing a `gui.open-team-inventory` holder reports `team-inventory` with
/// no items (the grid is filled for `free` only).
#[test]
fn closing_a_team_inventory_reports_team_inventory_and_no_items() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    let out = probe(&mut c, &mut srv, "teamgui equipo 3", "teamgui=ok");
    assert!(out.contains("teamgui=ok"), "the team GUI opened: {out}");
    c.sync(&mut srv, 3);
    assert!(c.open_id != 0, "the team GUI is open");

    c.close_menu(&mut srv);
    let out = probe(&mut c, &mut srv, "guiinfo", "guiinfo");
    assert!(
        out.contains("close=team-inventory,0,-1"),
        "the team-inventory close carries no items: {out}"
    );
}

/// `setCurrentItem(null)` is a real slot rewrite, not a no-op. The host must
/// write `None` back before the click engine reads the slot, exactly as it
/// already does for `setCursor(null)`.
#[test]
fn a_plugin_can_clear_the_clicked_current_item() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    srv.give(N, "stone", 1);
    c.sync(&mut srv, 4);
    probe(&mut c, &mut srv, "invclickclear on", "invclickclear=ok");

    // Container 0, first hotbar slot. With the slot cleared by the guest, an
    // empty-cursor PICKUP has nothing to take; the old writeback skipped
    // `None`, so the unmodified stone moved onto the cursor instead.
    c.clear_journal();
    c.click(&mut srv, 36);
    c.sync(&mut srv, 3);
    assert_eq!(
        c.count(wp::ContainerSetContent::ID),
        1,
        "a real setCurrentItem(null) costs exactly one full resync"
    );
    assert_eq!(srv.count_item(N, "stone"), 0, "the plugin-cleared slot is empty");
    assert_eq!(srv.player(N).inventory.carried.0, None, "the click cannot take the cleared slot");
    assert_eq!(c.inv[36].0, None, "the client received the cleared slot");

    // The same `None` writeback must clear an open menu's local slot, not only
    // a backing player-inventory slot.
    probe(&mut c, &mut srv, "guifree 3", "guifree=ok");
    c.sync(&mut srv, 3);
    assert_eq!(c.open_slot_name(0), Some("minecraft:diamond"), "the free GUI has its icon");
    c.click_open(&mut srv, 0);
    c.sync(&mut srv, 3);
    assert_eq!(c.open_slot_name(0), None, "the plugin-cleared GUI slot is empty");
    assert_eq!(srv.player(N).inventory.carried.0, None, "the GUI click cannot take the cleared slot");
}

/// Put one oak log in the 2x2 grid's first cell and wait for its result.
fn one_log_in_the_2x2_grid(srv: &mut TestServer, c: &mut FakeClient) {
    srv.give(N, "oak_log", 1);
    c.until(&mut *srv, "oak log in inventory", 400, |c| {
        c.inv_slot("minecraft:oak_log").is_some()
    });
    let source = c.inv_slot("minecraft:oak_log").expect("oak log in inventory") as i16;
    c.click(srv, source);
    c.sync(srv, 2);
    c.click(srv, 1);
    c.until(&mut *srv, "oak log in craft grid", 400, |c| {
        c.inv_slot("minecraft:oak_log") == Some(1)
            && c.inv_slot("minecraft:oak_planks") == Some(0)
    });
}

/// The 2x2 grid is backed by `craft_grid`, not `inventory.slots`. The click
/// listener must see that real log, and clearing it must happen before the
/// click engine can pick the log up.
#[test]
fn a_plugin_sees_and_can_clear_the_2x2_craft_grid_current_item() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    one_log_in_the_2x2_grid(&mut srv, &mut c);
    probe(&mut c, &mut srv, "invclickclear on", "invclickclear=ok");

    c.click(&mut srv, 1);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.player(N).inventory.carried.0,
        None,
        "the click cannot take the cleared grid slot"
    );
    let out = probe(&mut c, &mut srv, "invclickclear", "invclickclear=slot=1");
    assert!(
        out.contains("current=some:"),
        "the listener saw the real grid stack: {out}"
    );
    assert_eq!(
        srv.player(N).craft_grid[0].0,
        None,
        "the listener cleared the real grid backing"
    );
    assert_eq!(
        c.inv[1].0, None,
        "the client received the cleared grid slot"
    );
    assert_eq!(
        c.inv[0].0, None,
        "the emptied grid no longer has a craft result"
    );
}

/// Slot 0 has the same backing problem for the craft result: the listener
/// must see the planks and be able to clear them before the result is taken.
#[test]
fn a_plugin_sees_and_can_clear_the_2x2_craft_result_current_item() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    one_log_in_the_2x2_grid(&mut srv, &mut c);
    probe(&mut c, &mut srv, "invclickclear on", "invclickclear=ok");

    c.click(&mut srv, 0);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.player(N).inventory.carried.0,
        None,
        "the click cannot take the cleared result"
    );
    let out = probe(&mut c, &mut srv, "invclickclear", "invclickclear=slot=0");
    assert!(
        out.contains("current=some:"),
        "the listener saw the real result stack: {out}"
    );
    assert_eq!(
        srv.player(N).craft_grid[0].0.as_ref().map(|s| s.count),
        Some(1),
        "the cancelled take does not consume the grid input"
    );
    assert_eq!(
        c.inv[0].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:oak_planks")
    );
}

/// Mute (`on`) or unmute (`off`) the probe's `InventoryClick` listener, so the
/// same click can be measured with and without a handler.
fn inv_click_mute(c: &mut FakeClient, srv: &mut TestServer, on: bool) {
    let mode = if on { "on" } else { "off" };
    probe(c, srv, &format!("invclickmute {mode}"), "invclickmute=ok");
    c.sync(srv, 2);
}

/// A guest `InventoryClick` handler that changes nothing must not read as a
/// slot rewrite. An empty slot is `None` in the event, so a no-op click on one
/// costs no `ContainerSetContent`.
#[test]
fn a_noop_inventory_click_listener_does_not_resync_an_empty_slot_click() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    assert!(c.inv[EMPTY as usize].0.is_none(), "slot {EMPTY} starts empty");

    // Baseline: the same click with the probe's listener muted.
    inv_click_mute(&mut c, &mut srv, true);
    c.clear_journal();
    c.click_honest(&mut srv, EMPTY);
    let baseline = c.count(wp::ContainerSetContent::ID);
    assert_eq!(baseline, 0, "an empty-slot click with no listener resyncs nothing");

    // The listener on, leaving the clicked stack untouched.
    inv_click_mute(&mut c, &mut srv, false);
    c.clear_journal();
    c.click_honest(&mut srv, EMPTY);
    assert_eq!(
        c.count(wp::ContainerSetContent::ID),
        baseline,
        "a no-op listener must not add a full resync to an empty-slot click"
    );
}

/// The wire event carries an empty slot as `None` (`current=empty`), not as
/// `Some` zero-byte item — the value the bridge decodes back as `None` and the
/// comparison that used to misread every empty-slot click as a rewrite.
#[test]
fn an_empty_slot_reaches_the_inventory_click_event_as_none() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    assert!(c.inv[EMPTY as usize].0.is_none(), "slot {EMPTY} starts empty");
    c.click_honest(&mut srv, EMPTY);
    let out = probe(&mut c, &mut srv, "invclickclear", "invclickclear=slot");
    assert!(
        out.contains(&format!("slot={EMPTY},current=empty")),
        "the listener must see an empty slot as None: {out}"
    );
}

/// The same no-op handler on a placement from a full cursor into an empty
/// slot: the click engine's own diff is all that may go out.
#[test]
fn a_noop_inventory_click_listener_does_not_resync_a_cursor_placement() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    assert!(c.inv[EMPTY as usize].0.is_none(), "slot {EMPTY} starts empty");
    srv.give(N, "stone", 1);
    c.until(&mut srv, "stone in the inventory", 400, |c| {
        c.inv_slot("minecraft:stone").is_some()
    });
    let source = c.inv_slot("minecraft:stone").expect("stone in the inventory") as i16;

    // Muted setup: the stone onto the cursor, then the same placement click
    // that is measured below.
    inv_click_mute(&mut c, &mut srv, true);
    c.click_honest(&mut srv, source);
    assert_eq!(c.carried_name(), Some("minecraft:stone"), "the stone is on the cursor");
    c.clear_journal();
    c.click_honest(&mut srv, EMPTY);
    let baseline = c.count(wp::ContainerSetContent::ID);
    assert_eq!(baseline, 0, "a predicted placement with no listener resyncs nothing");
    assert_eq!(c.carried_name(), None, "the placement emptied the cursor");

    // Back to the same precondition: the stone on the cursor, the slot empty.
    c.click_honest(&mut srv, EMPTY);
    assert_eq!(c.carried_name(), Some("minecraft:stone"), "the stone is back on the cursor");

    // The listener on, leaving the clicked stack and the cursor untouched.
    inv_click_mute(&mut c, &mut srv, false);
    c.clear_journal();
    c.click_honest(&mut srv, EMPTY);
    assert_eq!(
        c.count(wp::ContainerSetContent::ID),
        baseline,
        "a no-op listener must not add a full resync to a cursor placement"
    );
    assert_eq!(c.carried_name(), None, "the placement emptied the cursor");
    assert_eq!(
        srv.player(N).inventory.slots[EMPTY as usize].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:stone"),
        "the placement landed in the clicked slot"
    );
}

/// Settle the client's mirror on the server's container-0 state id, so the
/// measured click cannot ride a stale id (a `fullResyncNeeded` tail resync
/// would mask the claims bug the tests below pin).
fn settle_inventory(srv: &mut TestServer, c: &mut FakeClient) {
    c.until_server(srv, "inventory flushed", 400, |s| {
        s.players.players
            .values()
            .any(|p| p.identity.name == N && p.inventory.dirty.is_empty())
    });
    let want = srv.player(N).inventory.state_id;
    c.until(srv, "inventory mirror caught up", 400, move |c| c.inv_state_id == want);
}

/// `item-stack` wire bytes as lowercase hex (`probe invclickcursor` input).
fn stack_hex(stack: &mc_protocol::item::ItemStack) -> String {
    use mc_protocol::Encode;
    let mut bytes = Vec::new();
    stack.encode(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A guest `setCurrentItem` rewrite of the clicked result changes the stack
/// the click engine takes, so the take still consumes the OTHER slots the
/// client predicted empty. The client's `changedSlots` claims were hashed from
/// its pre-rewrite simulation (`MultiPlayerGameMode.handleContainerInput`),
/// and the rewrite's `broadcastFullState` then overwrote the client's whole
/// menu mirror — so every claim describes a world the client no longer has.
/// Trusting one on a slot the take also changed (`ResultSlot.onTake`,
/// `ResultSlot`) leaves the client
/// showing the consumed input while the server has it empty.
#[test]
fn a_rewritten_craft_result_reconciles_every_slot_the_take_changed() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    one_log_in_the_2x2_grid(&mut srv, &mut c);
    let result = c.inv[0].0.clone().expect("the 2x2 craft result");
    assert_eq!(result.count, 4, "one log crafts four planks");
    assert_eq!(
        c.inv[1].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:oak_log"),
        "the log sits in the grid"
    );

    // The guest caps the clicked result to two planks (the `setCurrentItem`
    // `MaceEnchantNerf.onInventoryClick` performs on a take). The click is
    // still a take, so the log is consumed exactly as the client predicted.
    probe(&mut c, &mut srv, "invclickcount 2", "invclickcount=ok");
    settle_inventory(&mut srv, &mut c);
    c.click_predicted(
        &mut srv,
        0,
        0,
        0,
        &[(0, mc_protocol::item::Slot::default()), (1, mc_protocol::item::Slot::default())],
        mc_protocol::item::Slot(Some(result)),
    );

    assert_eq!(
        srv.player(N).craft_grid[0].0, None,
        "the take consumed the grid's log"
    );
    assert_eq!(
        srv.player(N).inventory.carried.0.as_ref().map(|s| s.count),
        Some(2),
        "the capped result went to the server cursor"
    );
    assert_eq!(
        c.inv[1].0, None,
        "the client mirror drops the log the take consumed"
    );
    assert_eq!(
        c.carried.0.as_ref().map(|s| s.count),
        Some(2),
        "the client cursor holds the rewritten take"
    );
    c.assert_inventory_synced(&srv);
}

/// A guest `setCursor` rewrite hands the click engine a stack no client
/// predicted, and the click then places it. The rewrite's `broadcastFullState`
/// resync is the client's mirror; the click's own carried claim (empty, from
/// its empty-cursor prediction) equals the post-click cursor, so installing it
/// hides the placement and leaves the rewritten stack on the client's cursor
/// (the server's is empty).
#[test]
fn a_cursor_rewrite_the_click_places_leaves_no_ghost_on_the_cursor() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    assert!(c.inv[EMPTY as usize].0.is_none(), "slot {EMPTY} starts empty");
    assert!(c.carried.0.is_none(), "the cursor starts empty");

    let stone = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").expect("stone"),
        count: 1,
        patch: Default::default(),
    };
    probe(
        &mut c,
        &mut srv,
        &format!("invclickcursor {}", stack_hex(&stone)),
        "invclickcursor=ok",
    );
    settle_inventory(&mut srv, &mut c);

    // The client predicts nothing (empty slot, empty cursor); the guest's
    // rewrite puts the stone on the cursor and the click engine places it.
    c.click_predicted(
        &mut srv,
        EMPTY,
        0,
        0,
        &[],
        mc_protocol::item::Slot::default(),
    );

    assert_eq!(
        srv.player(N).inventory.slots[EMPTY as usize].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:stone"),
        "the click placed the rewritten cursor stack"
    );
    assert!(
        srv.player(N).inventory.carried.0.is_none(),
        "the placement emptied the server cursor"
    );
    assert_eq!(c.carried_name(), None, "the client cursor holds no ghost stack");
    assert_eq!(
        c.inv[EMPTY as usize].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:stone"),
        "the client received the placement"
    );
    c.assert_inventory_synced(&srv);
}

/// Paper's CraftBukkit patch checks `containerMenu.stillValid(player)` in the OUTER
/// condition of `handleContainerClick`, so a click on an invalid menu is refused before
/// the `InventoryClickEvent` (`ServerGamePacketListenerImpl`, the
/// `CraftBukkit start - Call InventoryClickEvent` block sits inside the `stillValid`
/// branch). The probe records the last click the guest saw: a click on a chest whose
/// block is already gone must never reach it.
#[test]
fn a_click_on_a_broken_chest_never_reaches_the_plugin_listener() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    srv.cmd("setblock 2 201 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    c.sync(&mut srv, 4);
    c.place(&mut srv, CHEST, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the chest GUI is open");

    // A valid click reaches the guest, so the probe is a working witness.
    probe(&mut c, &mut srv, "invclickclear on", "invclickclear=ok");
    c.click_open(&mut srv, 0);
    let seen = probe(&mut c, &mut srv, "invclickclear", "invclickclear=slot=");
    assert!(seen.contains("slot=0"), "the valid click is dispatched: {seen}");

    // The chest block is gone while the menu is still open: the packet that follows
    // is refused before the click engine and before the event.
    probe(&mut c, &mut srv, "invclickclear on", "invclickclear=ok");
    srv.cmd("setblock 2 201 0 minecraft:air");
    assert!(srv.player(N).open_menu.is_some(), "the menu is still open server-side after the block goes away");
    c.click_open(&mut srv, 0);
    let line = probe(&mut c, &mut srv, "invclickclear", "invclickclear=");
    assert_eq!(line.trim(), "invclickclear=", "the invalid menu's click never reaches the guest");
    assert!(srv.player(N).open_menu.is_none(), "the tick closes the invalid menu");
}
