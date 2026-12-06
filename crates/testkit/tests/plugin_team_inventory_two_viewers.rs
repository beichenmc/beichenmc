//! Two holders of one plugin team inventory (`gui.open-team-inventory`, `TeamInventoryScen`: one
//! store per team). Viewer B opens before viewer A changes the team slot, so B's copy is stale.
//! B's next click must read the team store (refresh) and A's change must reach the store on
//! every accepted click (write-through). Without either, one stack reaches two players.
//! Needs the `probe` guest (skips when it is not built, like `plugin_gui_events`).
use beichen_server::gameplay::inventory::{handle_container_click, handle_container_close};
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const A: &str = "TeamViewA";
const B: &str = "TeamViewB";
const TEAM: &str = "red";

fn probe_wasm() -> bool {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"].into_iter().any(|p| target.join(p).join("probe.wasm").is_file())
}

fn boot() -> Option<(TestServer, FakeClient, FakeClient)> {
    if !probe_wasm() {
        assert!(
            std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
            "the probe guest is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set"
        );
        eprintln!("skipping: probe.wasm absent");
        return None;
    }
    let mut srv = TestServer::with_profile("probe").expect("boot the probe profile");
    beichen_server::plugins::install(&mut srv.server);
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let mut b = FakeClient::connect(&mut srv, B);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(B, 1.5, 201.0, 0.5);
    a.sync(&mut srv, 3);
    b.sync(&mut srv, 3);
    for n in [A, B] {
        srv.player_mut(n).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    }
    a.sync(&mut srv, 2);
    b.sync(&mut srv, 2);
    Some((srv, a, b))
}

/// The open-menu slot holding `item` (the team grid first, then the player's slots).
fn open_slot_named(c: &FakeClient, item: &str) -> Option<i16> {
    (0..c.open_items.len()).find(|&i| c.open_slot_name(i) == Some(item)).map(|i| i as i16)
}

#[test]
fn a_team_stack_moved_by_one_holder_cannot_be_taken_again_by_the_other() {
    let Some((mut srv, mut a, mut b)) = boot() else { return };
    srv.give(A, "iron_ingot", 1);
    a.until(&mut srv, "iron in A's inventory", 400, |c| c.inv_count("iron_ingot") == 1);

    // Both holders open the same team inventory; B's copy is empty from here on.
    a.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    b.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    a.until(&mut srv, "A's team menu", 400, |c| c.open_id != 0);
    b.until(&mut srv, "B's team menu", 400, |c| c.open_id != 0);

    // A puts the iron into team slot 0: pick up, then place (write-through to the team store).
    let iron = open_slot_named(&a, "minecraft:iron_ingot").expect("iron in A's open window");
    a.click_open(&mut srv, iron);
    a.click_open(&mut srv, 0);
    assert_eq!(a.carried.0, None, "A placed the iron");

    // B, whose copy still shows slot 0 empty, takes slot 0. Refresh must hand B the stored iron.
    b.click_open(&mut srv, 0);
    b.until(&mut srv, "B picked the team stack up", 400, |c| c.carried.0.is_some());
    assert_eq!(b.carried.0.as_ref().map(|s| s.item.name()), Some("minecraft:iron_ingot"));

    // A's copy still shows the iron in slot 0. Its next click refreshes from the store (empty now)
    // and must not take a second iron.
    a.click_open(&mut srv, 0);
    a.barrier(&mut srv);
    assert_eq!(a.carried.0, None, "A must not duplicate the stack B already holds");

    // Close both: the single iron ends in exactly one place.
    b.close_menu(&mut srv);
    a.close_menu(&mut srv);
    b.barrier(&mut srv);
    a.barrier(&mut srv);
    assert_eq!(a.inv_count("iron_ingot") + b.inv_count("iron_ingot"), 1, "one iron, no duplicate");
}

#[test]
fn team_inventory_accepts_clicks_and_drags_with_listening_guest() {
    let Some((mut srv, mut a, mut b)) = boot() else { return };
    srv.give(A, "iron_ingot", 2);
    a.until(&mut srv, "iron in A's inventory", 400, |c| c.inv_count("iron_ingot") == 2);
    a.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    a.until(&mut srv, "A's team menu", 400, |c| c.open_id != 0);

    // The probe listens to both InventoryClick and InventoryDrag, as the UHC guest does for /ti.
    let iron = open_slot_named(&a, "minecraft:iron_ingot").expect("iron in A's open window");
    a.click_open(&mut srv, iron);
    let mut single = a.carried.clone();
    let stack = single.0.as_mut().expect("InventoryClick let A pick up the iron");
    assert_eq!(stack.count, 2);
    stack.count = 1;

    // Right-button QUICK_CRAFT: start, visit two slots, then place one item into each.
    use beichen_menu::click::input::QUICK_CRAFT;
    let cursor = a.carried.clone();
    a.click_predicted(&mut srv, -999, 4, QUICK_CRAFT, &[], cursor.clone());
    a.click_predicted(&mut srv, 0, 5, QUICK_CRAFT, &[], cursor.clone());
    a.click_predicted(&mut srv, 1, 5, QUICK_CRAFT, &[], cursor);
    a.click_predicted(&mut srv, -999, 6, QUICK_CRAFT, &[(0, single.clone()), (1, single)], Default::default());
    assert_eq!(srv.cmd("probe drag").trim(), "drags=slots=2 before=true");

    // Another viewer reads the committed team slots and moves them back into player inventory.
    b.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    b.until(&mut srv, "B's team menu", 400, |c| c.open_id != 0);
    for slot in 0..2 {
        assert_eq!(b.open_slot_name(slot as usize), Some("minecraft:iron_ingot"));
        b.shift_click_open(&mut srv, slot);
        assert_eq!(b.open_slot_name(slot as usize), None);
    }
    assert_eq!(b.inv_count("iron_ingot"), 2);
    assert_eq!(a.inv_count("iron_ingot"), 0);
}

/// Vanilla refuses `ContainerClick` from a dead/dying player before `stillValid`
/// (`ServerGamePacketListenerImpl`). A team inventory is not an
/// exception: a dead viewer can neither QUICK_MOVE its shared stack into the
/// cleared survival inventory nor THROW it away. A live spectator host keeps
/// the existing `/ti` access.
#[test]
fn a_dead_team_inventory_viewer_cannot_move_items_but_a_live_spectator_can() {
    let Some((mut srv, mut a, mut b)) = boot() else { return };
    srv.give(A, "iron_ingot", 1);
    srv.give(B, "iron_ingot", 1);
    a.until(&mut srv, "iron in A's inventory", 400, |c| c.inv_count("iron_ingot") == 1);
    b.until(&mut srv, "iron in B's inventory", 400, |c| c.inv_count("iron_ingot") == 1);

    a.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    b.command(&mut srv, "probe teamgui blue 3");
    a.until(&mut srv, "A's team menu", 400, |c| c.open_id != 0);
    b.until(&mut srv, "B's team menu", 400, |c| c.open_id != 0);
    for c in [&mut a, &mut b] {
        let iron = open_slot_named(c, "minecraft:iron_ingot").expect("iron in the open window");
        c.click_open(&mut srv, iron);
        c.click_open(&mut srv, 0);
    }

    // `ServerPlayer.die` scatters the survival inventory but leaves the menu
    // object in place until respawn; the packet gate is what protects it.
    srv.cmd(&format!("kill {A}"));
    srv.cmd(&format!("kill {B}"));
    for _ in 0..40 {
        if srv.player(A).dead && srv.player(B).dead {
            break;
        }
        a.sync(&mut srv, 1);
        b.sync(&mut srv, 1);
    }
    assert!(srv.player(A).dead && srv.player(B).dead, "both viewers are on the death screen");
    assert_eq!(srv.count_item(A, "iron_ingot") + srv.count_item(B, "iron_ingot"), 0);

    use beichen_menu::click::input::{QUICK_MOVE, THROW};
    click_action_on_server(&mut srv, A, 0, 0, QUICK_MOVE);
    click_action_on_server(&mut srv, B, 0, 0, THROW);
    a.sync(&mut srv, 4);
    b.sync(&mut srv, 4);
    let red_store = srv.cmd(&format!("probe teamitems {TEAM}"));
    let blue_store = srv.cmd("probe teamitems blue");
    let inventory = srv.count_item(A, "iron_ingot") + srv.count_item(B, "iron_ingot");
    let cursor = a.carried.0.is_some() || b.carried.0.is_some();
    assert_eq!(
        (red_store.trim(), blue_store.trim(), inventory, cursor),
        ("teamitems=1", "teamitems=1", 0, false),
        "dead QUICK_MOVE and THROW must leave both team stacks untouched"
    );

    // The exemption is spectator-only, not death-only: the live spectator host
    // can still take the shared stack after the dead packet was refused.
    srv.player_mut(A).dead = false;
    srv.player_mut(A).health = 20.0;
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    click_action_on_server(&mut srv, A, 0, 0, QUICK_MOVE);
    a.sync(&mut srv, 4);
    assert_eq!(srv.count_item(A, "iron_ingot"), 1, "the live spectator keeps `/ti` access");
}

// ---------------------------------------------------------------------------
// Same-tick close vs a teammate's click (HungerG C1). A close is the
// `ServerboundContainerClose` a client sends on ESC, the quit
// (`remove_player_menus`) or the death-respawn path. The server refreshes a
// viewer's cached grid only once per player tick (`Server::player_tick` →
// `team_inventory_sync(refresh)`), so two packets applied in one
// `pump_events` reach the handlers back to back with no refresh between
// them. The direct calls below are exactly that order on the tick thread,
// without a socket race: no lived tick separates them.

/// One click of the open menu's `slot`, dispatched as
/// `ServerboundContainerClick` does, with no tick in between two calls.
fn click_action_on_server(srv: &mut TestServer, name: &str, slot: i16, button: i8, input: i32) {
    let (eid, container, state) = {
        let p = srv.player(name);
        let menu = p.open_menu.as_ref().unwrap_or_else(|| panic!("{name} has no open menu"));
        (p.eid, menu.id, menu.state_id)
    };
    // The client's claim for the post-click cursor is remote bookkeeping only
    // (the server diff comes from the real menu state); the empty claim covers
    // both the place (cursor empty) and the take (server sends it back).
    handle_container_click(
        &mut srv.server,
        eid,
        container,
        state,
        slot,
        button,
        input,
        Vec::new(),
        mc_protocol::item::HashedStack::Empty,
    );
}

/// One PICKUP of the open menu's `slot`.
fn click_on_server(srv: &mut TestServer, name: &str, slot: i16) {
    click_action_on_server(srv, name, slot, 0, 0);
}

/// Close the player's open menu through the server close path (ESC / quit /
/// death-respawn all end here).
fn close_on_server(srv: &mut TestServer, name: &str) {
    let (eid, container) = {
        let p = srv.player(name);
        (p.eid, p.open_menu.as_ref().unwrap_or_else(|| panic!("{name} has no open menu")).id)
    };
    handle_container_close(&mut srv.server, eid, container);
}

/// Iron on the whole server: every inventory slot, the cursor, and the team
/// store as the guest reads it (`gui.team-inventory` → `probe teamitems`).
fn iron_total(srv: &mut TestServer, players: &[&str], team: &str) -> i32 {
    let mut total = 0;
    for name in players {
        let p = srv.player(name);
        total += p
            .inventory
            .slots
            .iter()
            .filter_map(|s| s.0.as_ref())
            .filter(|s| s.item.name() == "minecraft:iron_ingot")
            .map(|s| s.count)
            .sum::<i32>();
        if let Some(stack) = p.inventory.carried.0.as_ref().filter(|s| s.item.name() == "minecraft:iron_ingot") {
            total += stack.count;
        }
    }
    let out = srv.cmd(&format!("probe teamitems {team}"));
    let stored: i32 = out
        .trim()
        .strip_prefix("teamitems=")
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or_else(|| panic!("teamitems reply: {out:?}"));
    total + stored
}

/// A takes the team stack, then B's close lands in the same tick with a frame
/// that still shows it. Writing B's cache back put the iron in the store while
/// A held it: one stack, two copies (dupe).
#[test]
fn a_take_then_a_teammates_close_in_one_tick_does_not_duplicate_the_stack() {
    let Some((mut srv, mut a, mut b)) = boot() else { return };
    srv.give(A, "iron_ingot", 1);
    a.until(&mut srv, "iron in A's inventory", 400, |c| c.inv_count("iron_ingot") == 1);

    a.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    a.until(&mut srv, "A's team menu", 400, |c| c.open_id != 0);
    let iron = open_slot_named(&a, "minecraft:iron_ingot").expect("iron in A's open window");
    a.click_open(&mut srv, iron);
    a.click_open(&mut srv, 0);
    assert_eq!(a.carried.0, None, "A placed the iron");
    assert_eq!(srv.cmd(&format!("probe teamitems {TEAM}")).trim(), "teamitems=1");

    // B opens after the placement and sees the stored iron.
    b.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    b.until(&mut srv, "B's team menu", 400, |c| c.open_id != 0);
    b.until(&mut srv, "B sees the team iron", 400, |c| open_slot_named(c, "minecraft:iron_ingot").is_some());

    click_on_server(&mut srv, A, 0);
    assert_eq!(
        srv.player(A).inventory.carried.0.as_ref().map(|s| (s.item.name(), s.count)),
        Some(("minecraft:iron_ingot", 1)),
        "A holds the team iron"
    );
    close_on_server(&mut srv, B);

    assert_eq!(iron_total(&mut srv, &[A, B], TEAM), 1, "one iron: A's cursor, nothing resurrected in the team store");
}

/// A places the stack, then B's close lands in the same tick with a frame that
/// predates the placement. Writing B's cache back erased what A had stored: the
/// stack was gone (loss).
#[test]
fn a_place_then_a_teammates_close_in_one_tick_does_not_lose_the_stack() {
    let Some((mut srv, mut a, mut b)) = boot() else { return };
    srv.give(A, "iron_ingot", 1);
    a.until(&mut srv, "iron in A's inventory", 400, |c| c.inv_count("iron_ingot") == 1);

    // Both holders open the empty team store.
    a.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    a.until(&mut srv, "A's team menu", 400, |c| c.open_id != 0);
    b.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    b.until(&mut srv, "B's team menu", 400, |c| c.open_id != 0);
    assert_eq!(srv.cmd(&format!("probe teamitems {TEAM}")).trim(), "teamitems=0");

    // A picks the iron up into the cursor; B's frame of the grid stays empty.
    let iron = open_slot_named(&a, "minecraft:iron_ingot").expect("iron in A's open window");
    a.click_open(&mut srv, iron);
    assert!(a.carried.0.is_some(), "A holds the iron");

    click_on_server(&mut srv, A, 0);
    assert_eq!(srv.cmd(&format!("probe teamitems {TEAM}")).trim(), "teamitems=1", "A's placement reached the store");
    close_on_server(&mut srv, B);

    assert_eq!(iron_total(&mut srv, &[A, B], TEAM), 1, "the placed iron is still exactly once");
    assert_eq!(srv.cmd(&format!("probe teamitems {TEAM}")).trim(), "teamitems=1", "B's stale close did not erase it");
}

/// The reverse order of the same tick: B's close lands first, then A's take.
/// Writing B's stale frame emptied the store, so A's click refreshed against an
/// empty store and took nothing — the stack vanished.
#[test]
fn a_teammates_close_then_a_take_in_one_tick_keeps_the_stack() {
    let Some((mut srv, mut a, mut b)) = boot() else { return };
    srv.give(A, "iron_ingot", 1);
    a.until(&mut srv, "iron in A's inventory", 400, |c| c.inv_count("iron_ingot") == 1);

    a.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    a.until(&mut srv, "A's team menu", 400, |c| c.open_id != 0);
    b.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    b.until(&mut srv, "B's team menu", 400, |c| c.open_id != 0);

    // A picks the iron up with a real click, then places it through one direct
    // click: no tick separates the two, so B's frame of the grid never sees it.
    let iron = open_slot_named(&a, "minecraft:iron_ingot").expect("iron in A's open window");
    a.click_open(&mut srv, iron);
    click_on_server(&mut srv, A, 0);
    assert_eq!(srv.cmd(&format!("probe teamitems {TEAM}")).trim(), "teamitems=1");

    close_on_server(&mut srv, B);
    click_on_server(&mut srv, A, 0);
    assert_eq!(
        srv.player(A).inventory.carried.0.as_ref().map(|s| (s.item.name(), s.count)),
        Some(("minecraft:iron_ingot", 1)),
        "A takes the stack the store still holds"
    );
    assert_eq!(iron_total(&mut srv, &[A, B], TEAM), 1, "the stack survives B's earlier close");
}

// ---------------------------------------------------------------------------
// Live fan-out of a teammate's move. `AbstractContainerMenu.broadcastChanges`
// (`AbstractContainerMenu`) runs every player
// tick and sends a `ContainerSetSlot` for each slot whose remote copy differs. Java has one
// shared `Inventory` per team, so a viewer that is NOT clicking still sees a teammate's
// take at once. The per-tick refresh (`team_inventory_sync(refresh)`) must therefore be
// followed by that same diff: one slot changed → one `ContainerSetSlot` with the menu's
// state id, no `ContainerSetContent`, and nothing once nothing changes.


#[test]
fn a_teammates_take_reaches_the_other_viewer_as_one_slot_diff_without_a_click() {
    let Some((mut srv, mut a, mut b)) = boot() else { return };
    srv.give(A, "iron_ingot", 1);
    a.until(&mut srv, "iron in A's inventory", 400, |c| c.inv_count("iron_ingot") == 1);
    a.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    b.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    a.until(&mut srv, "A's team menu", 400, |c| c.open_id != 0);
    b.until(&mut srv, "B's team menu", 400, |c| c.open_id != 0);

    // A places the iron into team slot 0 and sees it there.
    let iron = open_slot_named(&a, "minecraft:iron_ingot").expect("iron in A's open window");
    a.click_open(&mut srv, iron);
    a.click_open(&mut srv, 0);
    assert_eq!(a.open_slot_name(0), Some("minecraft:iron_ingot"), "A sees its own placement");

    // B takes the stack while A sits idle. A's client only pumps on its own steps, so the
    // diff the server sent during B's barrier waits in A's inbox until A steps.
    b.click_open(&mut srv, 0);
    b.until(&mut srv, "B picked the team stack up", 400, |c| c.carried.0.is_some());
    a.clear_journal();
    a.sync(&mut srv, 1);

    let a_menu = a.open_id;
    let sets: Vec<wp::ContainerSetSlot> = a
        .all::<wp::ContainerSetSlot>()
        .into_iter()
        .filter(|s| s.container_id == a_menu)
        .collect();
    assert_eq!(sets.len(), 1, "one team slot changed, so one ContainerSetSlot: {sets:?}");
    assert_eq!(sets[0].slot, 0, "the changed team slot");
    assert!(sets[0].stack.0.is_none(), "the slot is empty on the wire");
    let server_state = srv.player(A).open_menu.as_ref().expect("A's menu is open").state_id;
    assert_eq!(sets[0].state_id, server_state, "the diff carries the menu's state id");
    assert!(
        a.all::<wp::ContainerSetContent>().iter().all(|c| c.container_id != a_menu),
        "a one-slot change is not a full resend"
    );
    assert_eq!(a.open_slot_name(0), None, "A's client shows the team slot empty");

    // Nothing changed since: the per-tick pass must send nothing to A's menu.
    a.clear_journal();
    a.sync(&mut srv, 5);
    assert!(
        a.all::<wp::ContainerSetSlot>().iter().all(|s| s.container_id != a_menu),
        "no slot diff while nothing changes"
    );
    assert!(
        a.all::<wp::ContainerSetContent>().iter().all(|c| c.container_id != a_menu),
        "no resend while nothing changes"
    );
}

#[test]
fn set_open_menu_slot_on_a_team_slot_writes_through_to_the_store() {
    let Some((mut srv, mut a, _b)) = boot() else { return };
    a.command(&mut srv, &format!("probe teamgui {TEAM} 3"));
    a.until(&mut srv, "A's team menu", 400, |c| c.open_id != 0);

    // `player.set-open-menu-slot` writes team slot 2. The command's ten ticks each run the
    // per-tick refresh, which copies the store over the menu; the write must have reached it.
    a.command(&mut srv, "probe setopenslot 2 minecraft:iron_ingot");
    assert_eq!(a.open_slot_name(2), Some("minecraft:iron_ingot"), "A's view shows the write");
    assert_eq!(
        srv.cmd(&format!("probe teamitems {TEAM}")).trim(),
        "teamitems=1",
        "the team store holds the write"
    );
    a.sync(&mut srv, 3);
    assert_eq!(a.open_slot_name(2), Some("minecraft:iron_ingot"), "the next ticks keep the write");
}
