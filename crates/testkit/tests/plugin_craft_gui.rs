//! A guest that opens its own GUI inside `on-craft-item` must not get the craft result written into
//! it.
//!
//! `CraftItemEvent` runs from `ResultSlot.onTake` inside the click, and vanilla writes the mode's
//! `setCurrentItem` back through the `ResultSlot`/menu object the click captured
//! (`ServerGamePacketListenerImpl` keeps using `this.player.containerMenu`). When a
//! handler opens a menu of its own, that menu is detached from the click: the port used to write the
//! result into whatever menu was open afterwards, which on an editable guest GUI is an item
//! creation (the player takes it while the old grid was never consumed).

use beichen_server::gameplay::{EventKind, EventMask, GameMode};
use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "CraftGui";
const TABLE: BlockPos = BlockPos::new(2, 201, 0);

/// A craft listener without an `InventoryClick` listener: the 2x2 take must
/// stop at `craft_item_gate` itself when this hook replaces the menu.
struct CraftGuiMode;

impl GameMode for CraftGuiMode {
    fn listens(&self) -> EventMask {
        EventMask::EMPTY.with(EventKind::CraftItem)
    }

    fn on_craft_item(
        &mut self,
        server: &mut Server,
        player: i32,
        _result: &mut mc_protocol::item::ItemStack,
    ) -> bool {
        let menu = beichen_menu::menus::free_gui_menu(1, 6, &[], &[]);
        if let Some(p) = server.players.players.get_mut(&player) {
            p.open_menu = Some(menu);
        }
        true
    }
}

/// Whether the `probe` guest was built. `xtask gate`'s `plugins` step builds it; `xtask precheck`
/// (and a bare `cargo test`) do not — so these tests skip rather than fail there.
/// `BEICHEN_REQUIRE_PLUGIN_WASM=1` turns the skip into a failure for a run that must not silently pass.
fn probe_wasm() -> Option<std::path::PathBuf> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .map(|p| target.join(p).join("probe.wasm"))
        .find(|p| p.is_file())
}

/// Boot the `probe` profile and connect a survival player. `None` when the guest is not built.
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
    beichen_server::plugins::install(&mut srv.server);
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    Some((srv, c))
}

/// Run `probe <args>` as the player and hand back the reply line containing `expect`.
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

/// The open-menu wire slot holding `item`.
fn open_slot_of(c: &FakeClient, item: &str) -> Option<usize> {
    (0..c.open_items.len()).find(|i| c.open_slot_name(*i) == Some(item))
}

#[test]
fn a_gui_opened_inside_on_craft_item_does_not_receive_the_craft_result() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    let out = srv.cmd("setblock 2 201 0 minecraft:crafting_table");
    assert!(out.contains("Changed"), "the crafting table must land: {out}");
    srv.give(N, "oak_log", 1);
    c.sync(&mut srv, 4);
    c.place(&mut srv, TABLE, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the crafting table opens");

    // One log in the grid's first cell: the 3x3 produces 4 planks, so the result slot is not empty
    // and the craft gate runs on the take.
    let table_id = c.open_id;
    let log = open_slot_of(&c, "minecraft:oak_log").expect("the log is in the open menu");
    c.click_open(&mut srv, log as i16);
    c.click_open(&mut srv, 1);
    assert_eq!(c.open_slot_name(0), Some("minecraft:oak_planks"), "the grid produces a result");

    // Arm the guest: its `on-craft-item` opens a six-row free GUI of its own.
    probe(&mut c, &mut srv, "craftgui on", "craftgui=ok");
    c.clear_journal();
    c.click_open(&mut srv, 0);
    c.sync(&mut srv, 4);

    // The guest's GUI replaced the table (6 rows + the 36 inventory slots).
    assert_ne!(c.open_id, table_id, "the guest's GUI replaced the crafting table");
    assert_eq!(c.open_items.len(), 90, "the probe's six-row free GUI is open");
    assert_eq!(c.open_slot_name(0), None, "the craft result was not written into the guest's GUI");
    assert_eq!(c.carried_name(), None, "nothing was taken onto the cursor");
    assert_eq!(srv.count_item(N, "oak_planks"), 0, "the click created no planks");
    assert_eq!(srv.count_item(N, "oak_log"), 1, "the grid input returned to the inventory on close");
}

/// The inventory (2x2) crafting menu has no `open_menu` object before the hook.
/// Its identity is still `Some((0, None))`, so a GUI opened by `on-craft-item`
/// must stop the take instead of letting the old grid be consumed and its
/// result overwrite the replacement menu's cursor on close.
#[test]
fn a_gui_opened_inside_on_craft_item_does_not_receive_the_2x2_result() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    srv.server.set_game(Box::new(CraftGuiMode));
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "oak_log", 1);
    c.sync(&mut srv, 4);

    // Container 0: hotbar slot 36 -> 2x2 grid slot 1. One log makes four planks.
    c.click(&mut srv, 36);
    c.sync(&mut srv, 2);
    c.click(&mut srv, 1);
    c.sync(&mut srv, 4);
    assert_eq!(c.inv[0].0.as_ref().map(|s| s.item.name()), Some("minecraft:oak_planks"));

    let (eid, state) = {
        let p = srv.player(N);
        (p.eid, p.inventory.state_id)
    };
    beichen_server::gameplay::inventory::handle_container_click(
        &mut srv.server,
        eid,
        0,
        state,
        0,
        0,
        0,
        Vec::new(),
        mc_protocol::item::HashedStack::Empty,
    );

    assert_eq!(
        srv.player(N).open_menu.as_ref().map(|m| m.id),
        Some(1),
        "the hook opened its GUI"
    );
    assert!(matches!(
        srv.player(N).open_menu.as_ref().map(|m| &m.kind),
        Some(beichen_menu::MenuKind::FreeGui { rows: 6 })
    ));
    assert_eq!(srv.player(N).inventory.carried.0, None, "the old 2x2 result was not taken onto the cursor");
    assert_eq!(srv.count_item(N, "oak_planks"), 0, "the click created no planks");
    assert_eq!(srv.count_item(N, "oak_log"), 0, "the unconsumed input is still in the 2x2 grid");
    assert_eq!(
        srv.player(N).craft_grid[0].0.as_ref().map(|s| s.count),
        Some(1),
        "the replacement stopped the old menu before it consumed the input"
    );
}
