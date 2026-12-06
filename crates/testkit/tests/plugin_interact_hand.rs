//! `player-interact` carries the interacting hand and that hand's stack.
//!
//! Vanilla reads the hand off the packet — `ServerboundUseItemPacket.hand()`
//! feeds `ServerPlayerGameMode.useItem(..., InteractionHand)`
//! (`ServerGamePacketListenerImpl`,
//! `ServerPlayerGameMode`), and `ServerboundUseItemOnPacket` does the
//! same on the block path (`ServerGamePacketListenerImpl`) — and
//! Bukkit's `PlayerInteractEvent` carries that hand with `getItem()` = the
//! stack in it. The UHC lobby gadget gates on `getHand() == HAND`
//! (`LobbyGadgetManager.onInteract`), so a bridge that leaves `hand` null (or
//! reports the main-hand slot for an off-hand click) never fires it.
//!
//! Read back through the `probe` guest (`probe interact`), which records the
//! record `plugins/bridge.rs` built.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::Encode;

const N: &str = "HandBot";
const BLOCK: BlockPos = BlockPos::new(1, 201, 0);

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
    if probe_wasm().is_none() {
        assert!(
            std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
            "the probe guest is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
             (cd plugins && cargo build --release -p probe)"
        );
        eprintln!("skipping: plugins/target/wasm32-wasip2/{{release,debug}}/probe.wasm absent");
        return None;
    }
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

/// Run `probe <args>` as the player and hand back the reply line containing
/// `expect`.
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

/// The `item=<hex>` field of a `probe interact` reply.
fn item_hex(reply: &str) -> String {
    reply
        .split_whitespace()
        .find_map(|f| f.strip_prefix("item="))
        .unwrap_or_default()
        .to_string()
}

/// `stack_to_bytes` (`crates/server/src/plugins/ctx.rs`) — the encoding the
/// event carries — as lowercase hex, for a one-item stack of `item`.
fn encoded(item: &str, count: i32) -> String {
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name(item).expect("registered item"),
        count,
        patch: Default::default(),
    };
    let mut out = Vec::new();
    stack.encode(&mut out);
    out.iter().map(|b| format!("{b:02x}")).collect()
}

/// Diamond in the main hand, dirt in the off hand — the two stacks the event
/// must tell apart.
fn two_hands(srv: &mut TestServer, c: &mut FakeClient) {
    srv.give(N, "diamond", 1);
    c.sync(srv, 2);
    c.hold(srv, "diamond");
    srv.give(N, "dirt", 1);
    c.sync(srv, 2);
    c.to_offhand(srv, "dirt");
    c.sync(srv, 2);
}

/// `use_item` names its hand, and the event reports that hand and that hand's
/// stack: main hand → `Hand.MAIN_HAND` + the diamond, off hand →
/// `Hand.OFF_HAND` + the dirt.
#[test]
fn an_air_use_carries_the_packet_hand_and_that_hands_stack() {
    let Some((mut srv, mut c)) = boot() else { return };
    two_hands(&mut srv, &mut c);

    c.use_item(&mut srv, 0);
    let main = probe(&mut c, &mut srv, "interact", "action=");
    assert!(main.contains("action=right-click-air"), "{main}");
    assert!(
        main.contains("hand=main"),
        "the main-hand use packet maps to Hand.MAIN_HAND: {main}"
    );
    assert_eq!(item_hex(&main), encoded("minecraft:diamond", 1), "{main}");

    c.use_item(&mut srv, 1);
    let off = probe(&mut c, &mut srv, "interact", "action=");
    assert!(off.contains("action=right-click-air"), "{off}");
    assert!(
        off.contains("hand=off"),
        "the off-hand use packet maps to Hand.OFF_HAND: {off}"
    );
    assert_eq!(item_hex(&off), encoded("minecraft:dirt", 1), "{off}");
}

/// The block path (`use_item_on`) carries the same hand and stack: an off-hand
/// click reports `Hand.OFF_HAND` with the off-hand stack, not the main-hand
/// slot the bridge used to read.
#[test]
fn a_block_interact_carries_the_packet_hand_and_that_hands_stack() {
    let Some((mut srv, mut c)) = boot() else { return };
    two_hands(&mut srv, &mut c);
    srv.cmd("setblock 1 201 0 minecraft:stone");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    let cursor = Vec3 { x: 0.5, y: 0.0, z: 0.5 };

    c.place_hand_at(&mut srv, BLOCK, 1, cursor, 0);
    let main = probe(&mut c, &mut srv, "interact", "action=");
    assert!(main.contains("action=right-click-block"), "{main}");
    assert!(
        main.contains("hand=main"),
        "the main-hand useOn packet maps to Hand.MAIN_HAND: {main}"
    );
    assert_eq!(item_hex(&main), encoded("minecraft:diamond", 1), "{main}");

    c.place_hand_at(&mut srv, BLOCK, 1, cursor, 1);
    let off = probe(&mut c, &mut srv, "interact", "action=");
    assert!(off.contains("action=right-click-block"), "{off}");
    assert!(
        off.contains("hand=off"),
        "the off-hand useOn packet maps to Hand.OFF_HAND: {off}"
    );
    assert_eq!(
        item_hex(&off),
        encoded("minecraft:dirt", 1),
        "the off-hand event reports the off-hand stack: {off}"
    );
}
