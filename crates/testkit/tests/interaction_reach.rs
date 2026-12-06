//! Interaction reach — the one vanilla gate every handler-side interaction uses.
//!
//! Vanilla 26.3 (`...`): `Player.isWithinBlockInteractionRange`
//! (`Player`) and `Player.isWithinEntityInteractionRange`
//!  read the `block_interaction_range` (4.5) and
//! `entity_interaction_range` (3.0) attributes (plus the creative
//! `+0.5`/`+2.0` modifiers of `ServerPlayer`) and add the handler's
//! verification buffer (`ServerPlayer`: 1.0 blocks, 3.0 entities).
//! `handleUseItemOn` refuses the interaction AND both block re-asserts out of
//! reach while still acking the sequence (`ServerGamePacketListenerImpl`,
//! ); `handleBlockBreakAction` refuses first of all
//! (`ServerPlayerGameMode`); `handlePickItemFromBlock`/`FromEntity`
//! `handleInteract`; `SignBlockEntity.updateSignText`
//! needs the sign's allowed editor; a menu's `stillValid` uses the
//! 4.0 buffer (`AbstractContainerMenu`).
//!
//! Geometry (`setup_platform`: stone at y=200, feet at 201.0, standing eye at
//! 202.62): a block cell at x = 5 is 4.5+0.62 blocks away (inside the 5.5 budget),
//! a chest at x = 6 is 5.535 away (outside it, inside the creative 6.0), a cell at
//! x = 7 is 6.53 away (outside both). The values come from the vanilla formula;
//! the packet-level out-of-range click is compared against a dedicated 26.3
//! oracle by `packet_diff`'s `reach` scenario (see the slice report).
//!
//! Every refusal test here sends with the harness's `*_from_here` variants
//! (`place_from_here`, `start_dig_from_here`, `interact_entity_from_here`, …):
//! the plain helpers put the bot within reach first, the way a real client can
//! only click what it stands next to (`ServerGamePacketListenerImpl
//! .handleUseItemOn`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "ReachBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    c.clear_journal();
    (srv, c)
}

/// The `block_update` re-asserts (`ClientboundBlockUpdatePacket`) the server sent
/// this client for `pos`.
fn block_updates_at(c: &FakeClient, pos: BlockPos) -> usize {
    c.all::<wp::BlockUpdate>().into_iter().filter(|u| u.pos == pos).count()
}

fn chest(srv: &mut TestServer, pos: BlockPos) {
    let (x, y, z) = (pos.x, pos.y, pos.z);
    srv.cmd(&format!("setblock {x} {y} {z} minecraft:chest"));
    srv.tick_n(2);
}

#[test]
fn a_click_in_reach_opens_the_chest() {
    let (mut srv, mut c) = boot();
    let cell = BlockPos::new(5, 201, 0);
    chest(&mut srv, cell);
    c.sync(&mut srv, 2);
    c.clear_journal();
    // 4.54 blocks from the eye: inside `block_interaction_range` 4.5 + 1.0.
    c.place(&mut srv, cell, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "the chest menu opens");
    assert_eq!(block_updates_at(&c, cell), 1, "the clicked cell is re-asserted");
    assert_eq!(block_updates_at(&c, BlockPos::new(5, 202, 0)), 1, "and its clicked face");
}

#[test]
fn a_click_out_of_reach_is_refused_and_still_acked() {
    let (mut srv, mut c) = boot();
    let cell = BlockPos::new(6, 201, 0);
    chest(&mut srv, cell);
    c.sync(&mut srv, 2);
    c.clear_journal();
    // 5.535 blocks from the eye: past 4.5 + 1.0, so vanilla skips the whole
    // handled branch. `place` waits for the sequence ack, so reaching this line
    // is the "still acked" half of the rule.
    c.place_from_here(&mut srv, cell, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_none(), "no menu opens out of reach");
    assert_eq!(block_updates_at(&c, cell), 0, "no re-assert of the clicked cell");
    assert_eq!(
        block_updates_at(&c, BlockPos::new(6, 202, 0)),
        0,
        "no re-assert of the clicked face"
    );
}

#[test]
fn a_hit_outside_the_clicked_block_is_refused() {
    let (mut srv, mut c) = boot();
    let cell = BlockPos::new(1, 201, 0);
    chest(&mut srv, cell);
    // The chest's block update crosses the socket on its own clock: settle it before the journal is cleared.
    c.sync_settled(&mut srv, 2);
    c.clear_journal();
    // Within reach, but the location the client claims is 4.5 blocks off the
    // block centre — `Math.abs(distance.x()) < 1.0000001` fails.
    c.place_at_from_here(&mut srv, cell, 1, Vec3 { x: 5.0, y: 0.5, z: 0.5 });
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_none(), "the chest does not open");
    assert_eq!(block_updates_at(&c, cell), 0, "no re-asserts for a bad hit location");
    // The same click with an honest location works, so the refusal is the
    // location check and not the block.
    c.place(&mut srv, cell, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "the honest hit opens the chest");
}

#[test]
fn a_nonfinite_hit_is_refused_on_every_axis() {
    let (mut srv, mut c) = boot();
    let cell = BlockPos::new(1, 201, 0);
    chest(&mut srv, cell);
    c.sync_settled(&mut srv, 2);
    c.clear_journal();

    // All three ordered comparisons must succeed (`ServerGamePacketListenerImpl`).
    for cursor in [
        Vec3 { x: f64::NAN, y: 0.5, z: 0.5 },
        Vec3 { x: 0.5, y: f64::NAN, z: 0.5 },
        Vec3 { x: 0.5, y: 0.5, z: f64::NAN },
    ] {
        // The helper also waits for the sequence acknowledgement.
        c.place_at_from_here(&mut srv, cell, 1, cursor);
        c.sync_settled(&mut srv, 2);
        assert!(srv.player(N).open_menu.is_none(), "non-finite hit opens the chest: {cursor:?}");
        assert_eq!(block_updates_at(&c, cell), 0, "no re-asserts for a bad hit location");
    }
}

#[test]
fn the_block_gate_follows_the_attribute() {
    let (mut srv, mut c) = boot();
    let cell = BlockPos::new(6, 201, 0);
    chest(&mut srv, cell);
    c.sync(&mut srv, 2);
    c.clear_journal();
    assert!(
        srv.cmd("attribute ReachBot block_interaction_range base set 12").contains("12"),
        "the attribute command applies"
    );
    srv.tick_n(1);
    c.clear_journal();
    // 5.535 away is inside 12 + 1.0 now. Sent from the same spot as the
    // refused click below (`place_from_here`): this test measures the
    // attribute, so neither click may move the bot.
    c.place_from_here(&mut srv, cell, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "the raised attribute opens the gate");
    c.close_menu(&mut srv);
    c.sync(&mut srv, 2);
    srv.cmd("attribute ReachBot block_interaction_range base reset");
    srv.tick_n(1);
    c.clear_journal();
    c.place_from_here(&mut srv, cell, 1);
    c.sync(&mut srv, 4);
    assert!(
        srv.player(N).open_menu.is_none(),
        "back at 4.5 the same click is refused again"
    );
    assert_eq!(block_updates_at(&c, cell), 0, "and no re-asserts");
}

#[test]
fn an_out_of_reach_dig_does_nothing() {
    let (mut srv, mut c) = boot();
    let far = BlockPos::new(10, 200, 0);
    c.start_dig_from_here(&mut srv, far, 1);
    c.stop_dig_from_here(&mut srv, far, 1);
    srv.tick_n(3);
    assert_eq!(srv.block_name(far), "minecraft:stone", "out of reach: the block survives");
    assert!(c.destroy_stage(far).is_none(), "no break progress for an out-of-reach dig");
    // The gate sits before the creative branch (`ServerPlayerGameMode`),
    // so a creative player cannot insta-break a block out of reach either.
    srv.cmd("gamemode creative ReachBot");
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.start_dig_from_here(&mut srv, far, 1);
    srv.tick_n(2);
    assert_eq!(srv.block_name(far), "minecraft:stone", "creative does not bypass the reach gate");
    // And in reach the same dig does break it.
    let near = BlockPos::new(2, 200, 0);
    c.start_dig(&mut srv, near, 1);
    srv.tick_n(2);
    assert_eq!(srv.block_name(near), "minecraft:air", "the in-reach dig breaks the block");
}

#[test]
fn an_out_of_reach_pick_gives_nothing() {
    let (mut srv, mut c) = boot();
    srv.cmd("gamemode creative ReachBot");
    c.sync(&mut srv, 2);
    srv.cmd("clear ReachBot");
    c.clear_journal();
    // 6.53 blocks: outside even the creative 5.0 + 1.0.
    c.send(
        sb::PickItemFromBlock::ID,
        &sb::PickItemFromBlock { pos: BlockPos::new(7, 200, 0), include_data: false },
    );
    c.sync_settled(&mut srv, 2);
    assert_eq!(
        srv.count_item(N, "stone"),
        0,
        "no stone is picked out of reach"
    );
    // 4.78 blocks is inside.
    c.send(
        sb::PickItemFromBlock::ID,
        &sb::PickItemFromBlock { pos: BlockPos::new(5, 200, 0), include_data: false },
    );
    c.sync_settled(&mut srv, 2);
    assert!(
        srv.count_item(N, "stone") > 0,
        "the in-reach pick puts stone in the creative inventory"
    );
}

#[test]
fn an_out_of_reach_entity_pick_gives_nothing() {
    let (mut srv, mut c) = boot();
    srv.cmd("gamemode creative ReachBot");
    c.sync(&mut srv, 2);
    srv.cmd("clear ReachBot");
    // Creative carries `entity_interaction_range` 3.0 + 2.0 (`ServerPlayer`),
    // so the gate is 8.0 blocks from the eye: 10.6 is out, 2.7 is in.
    let far = srv.summon("minecraft:cow", 11.5, 201.0, 0.5, "{NoAI:1b}");
    let near = srv.summon("minecraft:cow", 3.5, 201.0, 0.5, "{NoAI:1b}");
    srv.tick_n(2);
    c.clear_journal();
    c.send(
        sb::PickItemFromEntity::ID,
        &sb::PickItemFromEntity { id: far, include_data: false },
    );
    // `sync_settled` for the delivery checks below: the picker answers in the
    // tick the packet lands in, and a bare `sync(2)` raced it once in 30 stress
    // runs.
    c.sync_settled(&mut srv, 2);
    assert_eq!(
        srv.count_item(N, "cow_spawn_egg"),
        0,
        "an out-of-reach entity is not picked"
    );
    c.send(
        sb::PickItemFromEntity::ID,
        &sb::PickItemFromEntity { id: near, include_data: false },
    );
    c.sync_settled(&mut srv, 2);
    assert!(
        srv.count_item(N, "cow_spawn_egg") > 0,
        "the in-reach pick gives the spawn egg"
    );
}

#[test]
fn an_out_of_reach_entity_interact_does_nothing() {
    let (mut srv, mut c) = boot();
    let far = srv.summon("minecraft:cow", 8.5, 201.0, 0.5, "{NoAI:1b}");
    srv.give(N, "bucket", 1);
    c.hold(&mut srv, "bucket");
    srv.tick_n(2);
    c.clear_journal();
    // 7.5+ blocks away: `isWithinEntityInteractionRange(cow, 3.0)` fails, so
    // `Entity.interact` (the milk flow) never runs.
    c.interact_entity_from_here(&mut srv, far, 0);
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item(N, "milk_bucket"), 0, "no milk out of reach");
    assert_eq!(srv.count_item(N, "bucket"), 1, "the bucket is untouched");
    // Walk next to the cow and the same interact milks it.
    srv.tp(N, 7.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, far, 0);
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item(N, "milk_bucket"), 1, "the in-reach interact milks");
}

#[test]
fn a_sign_needs_its_editor() {
    let (mut srv, mut c) = boot();
    let sign = BlockPos::new(1, 201, 0);
    srv.cmd("setblock 1 201 0 minecraft:oak_sign");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    c.clear_journal();
    // `SignBlockEntity.updateSignText` refuses a player who is not
    // the sign's allowed editor — this client never opened it.
    c.send(
        sb::SignUpdate::ID,
        &sb::SignUpdate { pos: sign, lines: ["forged".into(), String::new(), String::new(), String::new()], slot: 0 },
    );
    // `sync_settled` (sync + barrier) so the negative check reads a delivered
    // packet stream, not a race against the writer thread.
    c.sync_settled(&mut srv, 2);
    assert!(
        !c.saw::<wp::BlockEntityData>(),
        "a forged sign write sends no block-entity update"
    );
    // Opening the editor and writing then works: the right click is the only
    // thing that records this player as the sign's allowed editor
    // (`SignBlock.openTextEdit` → `setAllowedPlayerEditor`).
    c.place(&mut srv, sign, 1);
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.send(
        sb::SignUpdate::ID,
        &sb::SignUpdate { pos: sign, lines: ["hello".into(), String::new(), String::new(), String::new()], slot: 0 },
    );
    c.sync_settled(&mut srv, 2);
    assert!(
        c.saw::<wp::BlockEntityData>(),
        "the allowed editor's write is broadcast"
    );
}

#[test]
fn a_menu_closes_when_the_player_walks_away() {
    let (mut srv, mut c) = boot();
    let cell = BlockPos::new(1, 201, 0);
    chest(&mut srv, cell);
    c.sync(&mut srv, 2);
    c.place(&mut srv, cell, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "the chest is open");
    // 10.5 blocks from the block: past `block_interaction_range` 4.5 + the 4.0
    // menu buffer, so `stillValid` fails and the tick closes the menu.
    srv.tp(N, 12.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_none(), "the menu closes out of the 4.0 buffer");
}

/// `AbstractContainerMenu.stillValid` for a furnace (`Container.stillValidBlockEntity`, `Container`):
/// breaking the furnace closes its menu on the player's next tick.
#[test]
fn a_furnace_menu_closes_when_its_furnace_is_broken() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 1 201 0 minecraft:furnace");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.place(&mut srv, BlockPos::new(1, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "the furnace is open");
    srv.cmd("setblock 1 201 0 minecraft:air");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).open_menu.is_none(), "the broken furnace closes its menu");
}

/// `AbstractContainerMenu.stillValid` for a chest (`ChestMenu.stillValid` → `Container.stillValidBlockEntity`):
/// breaking the chest closes its menu on the player's next tick.
#[test]
fn a_chest_menu_closes_when_its_chest_is_broken() {
    let (mut srv, mut c) = boot();
    let cell = BlockPos::new(1, 201, 0);
    chest(&mut srv, cell);
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.place(&mut srv, cell, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "the chest is open");
    srv.cmd("setblock 1 201 0 minecraft:air");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).open_menu.is_none(), "the broken chest closes its menu");
}

/// The harness side of the rule: a plain interaction helper stands the bot
/// inside the envelope first (like a client that walked up to the block), and
/// the `*_from_here` variant sends from wherever it is so the server's refusal
/// is what the test observes. Without this split every out-of-reach test would
/// either be silently refused or silently teleport-dependent.
#[test]
fn the_plain_helper_stands_in_reach_and_the_raw_one_does_not() {
    let (mut srv, mut c) = boot();
    let near = BlockPos::new(14, 201, 0);
    chest(&mut srv, near);
    c.sync(&mut srv, 2);
    c.clear_journal();
    // 13.5 blocks from the boot spot: only a moved bot can click it.
    c.place(&mut srv, near, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_some(), "the helper puts the bot inside the block range");
    // The bot left its boot spot and the client mirror follows the standing
    // cell (two out from the chest on one axis).
    let stood = c.pos;
    assert!(
        (stood.x - 14.5).abs() <= 2.0 && (stood.z - 0.5).abs() <= 2.0 && stood.y == 201.0,
        "the client's position mirror follows the standing cell, got {stood:?}"
    );
    c.close_menu(&mut srv);
    c.sync(&mut srv, 2);

    // The raw send never moves: a chest 16 blocks away stays closed.
    let far = BlockPos::new(30, 201, 0);
    chest(&mut srv, far);
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.place_from_here(&mut srv, far, 1);
    c.sync(&mut srv, 4);
    assert!(srv.player(N).open_menu.is_none(), "the raw send is refused by the reach gate");
    assert_eq!(c.pos, stood, "and the raw send did not move the bot");
}

#[test]
fn the_reach_helper_uses_server_feet_before_the_client_receives_the_teleport() {
    let (mut srv, mut c) = boot();
    c.until(&mut srv, "lower platform teleport", 400, |c| c.pos.y == 201.0);
    let target = BlockPos::new(14, 231, 0);
    chest(&mut srv, target);
    srv.cmd("setblock 14 230 2 minecraft:stone");

    // Both floors can hold the bot, but only the upper one is in reach.
    // A console tp is already authoritative without pumping the fake client.
    srv.tp(N, 0.5, 231.0, 0.5);
    assert_eq!(c.pos.y, 201.0, "the client's position mirror is still on the lower floor");
    assert_eq!(srv.player(N).pos.y, 231.0, "the server has applied the teleport");

    c.place(&mut srv, target, 1);
    assert_eq!(srv.player(N).pos.y, 231.0, "the helper stands on the upper floor");
    assert!(srv.player(N).open_menu.is_some(), "the click reaches the chest");
}
