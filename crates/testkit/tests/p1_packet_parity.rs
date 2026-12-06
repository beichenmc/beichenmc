//! Three clientbound divergences the `packet_diff` P1 scenarios found against the
//! vanilla 26.2 oracle (`tools/bots/packet_diff.js`, `wt/scenarios1`), each as a
//! test that FAILS before its fix:
//!
//! 1. `block_break_animation` reached the DIGGER. Vanilla's
//!    `ServerLevel.destroyBlockProgress` sends it to every other player in the
//!    level within 32 blocks and skips the breaker, whose client draws the crack
//!    from its own prediction (`ServerLevel`).
//! 2. Eating never sent `set_slot`. `LivingEntity.completeUsingItem` →
//!    `ItemStack.finishUsingItem` → `setItemInHand` dirties the slot
//!    (`LivingEntity`) and the menu's `broadcastChanges` turns
//!    that into a slot send — without it the client keeps the ghost stack.
//! 3. Eating sent an unsolicited `set_health`. Vanilla gates it on
//!    health/food/zero-saturation change (`ServerPlayer`), so a
//!    saturation change inside the non-zero range sends nothing.
//!
//! The fourth (the post-respawn `player_position` relative mask) is asserted in
//! `teleport_relatives.rs`, next to the `/teleport` path it belongs to.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const BREAKER: &str = "Brk";
const WATCHER: &str = "Wat";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut breaker = FakeClient::connect(&mut srv, BREAKER);
    srv.tp(BREAKER, 0.5, 201.0, 0.5);
    srv.player_mut(BREAKER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    // A second player inside the 32-block radius: vanilla's progress loop is
    // `player.getId() != id`, so this one MUST still receive the stages.
    let mut watcher = FakeClient::connect(&mut srv, WATCHER);
    srv.tp(WATCHER, 3.5, 201.0, 0.5);
    breaker.sync(&mut srv, 8);
    watcher.sync(&mut srv, 8);
    (srv, breaker, watcher)
}

/// `ServerLevel.destroyBlockProgress` skips the breaker (`ServerLevel`).
#[test]
fn break_progress_never_reaches_the_digger() {
    let (mut srv, mut breaker, mut watcher) = boot();
    srv.cmd("setblock 2 200 0 minecraft:stone");
    srv.tick_n(2);
    breaker.clear_journal();
    watcher.clear_journal();

    srv.server.gameplay_break_stage_for_test(
        srv.eid(BREAKER),
        BlockPos::new(2, 200, 0),
        4,
    );
    breaker.sync(&mut srv, 3);
    watcher.sync(&mut srv, 3);

    let pos = BlockPos::new(2, 200, 0);
    assert_eq!(
        breaker.destroy_stage(pos),
        None,
        "the digger draws its own crack overlay; vanilla sends him no block_break_animation (ServerLevel)",
    );
    assert_eq!(
        watcher.destroy_stage(pos),
        Some(4),
        "every OTHER player within 32 blocks must get the stage (ServerLevel)",
    );
}

/// Clearing the overlay (`stage -1`) is skipped for the breaker the same way.
#[test]
fn break_progress_clear_never_reaches_the_digger() {
    let (mut srv, mut breaker, _watcher) = boot();
    srv.cmd("setblock 2 200 0 minecraft:stone");
    srv.tick_n(2);
    breaker.clear_journal();
    srv.server.gameplay_break_stage_for_test(srv.eid(BREAKER), BlockPos::new(2, 200, 0), -1);
    breaker.sync(&mut srv, 3);
    assert_eq!(breaker.destroy_stage(BlockPos::new(2, 200, 0)), None);
}

/// `completeUsingItem` → `setItemInHand` → `broadcastChanges` sends the eaten
/// stack's new count, and the food/health send is gated, not unconditional.
#[test]
fn eating_syncs_the_consumed_stack_and_gates_set_health() {
    let (mut srv, mut c, _watcher) = boot();
    srv.give(BREAKER, "golden_apple", 2);
    c.hold(&mut srv, "golden_apple");
    c.sync(&mut srv, 6);

    let slot = 36 + srv.player(BREAKER).inventory.selected as usize;
    c.clear_journal();

    // Start and finish the use through the real serverbound path.
    assert!(srv.server.gameplay_use_item_for_test(srv.eid(BREAKER)), "the use did not start");
    c.clear_journal();
    srv.server.gameplay_finish_use_for_test(srv.eid(BREAKER));
    c.sync(&mut srv, 6);

    let slots = c.all::<wp::ContainerSetSlot>();
    let eaten = slots.iter().find(|s| s.slot as usize == slot);
    let eaten = eaten.unwrap_or_else(|| {
        panic!(
            "the consumed stack's set_slot never arrived (slot {slot}); the client keeps a ghost apple. Got slots: {:?}",
            slots.iter().map(|s| s.slot).collect::<Vec<_>>(),
        )
    });
    assert_eq!(
        eaten.stack.0.as_ref().map(|s| s.count),
        Some(1),
        "the stack went 2 -> 1",
    );

    // Vanilla sends `set_health` only when health changed, the food level
    // changed, or saturation crossed zero (`ServerPlayer`). A
    // golden apple at full food moves health and saturation-within-nonzero, so
    // the only send that may appear is one for a HEALTH change — never an
    // unconditional food/saturation echo.
    let health = c.all::<wp::SetHealth>();
    for h in &health {
        assert!(
            h.health != 20.0 || h.food != 20 || h.saturation == 0.0,
            "unsolicited set_health: vanilla's gate at ServerPlayer would not have sent {h:?}",
        );
    }
}

/// `LivingEntity.heal` (`LivingEntity`) only writes
/// `DATA_HEALTH_ID`: vanilla's ONE `ClientboundSetHealthPacket` sender is the
/// `ServerPlayer.doTick` gate (`ServerPlayer`), so a heal whose
/// clamp changes nothing sends nothing, and a heal that lands sends once.
///
/// The packet_diff `uhc-blaze` scenario kept reading an extra `update_health`
/// on ours where `damage_event` was identical: a heal that ran inside the
/// capture window shipped its own packet ahead of the gate — most visibly a
/// no-op heal (`instant_health` still ticking at full health), which the gate
/// alone would never emit.
#[test]
fn a_no_op_heal_sends_no_set_health() {
    let (mut srv, mut c, _watcher) = boot();
    c.sync(&mut srv, 4);
    c.clear_journal();

    // Full health: the heal's clamp is a no-op (`health > 0` → `setHealth`
    // with the same value). An eager send here is one the gate never produces.
    assert_eq!(srv.player(BREAKER).health, 20.0, "setup health");
    let eid = srv.eid(BREAKER);
    beichen_server::gameplay::health::heal_player(&mut srv.server, eid, 1.0);
    c.sync(&mut srv, 4);

    let health = c.all::<wp::SetHealth>();
    assert!(
        health.is_empty(),
        "a heal that changes nothing must not reach the wire \
         (`LivingEntity.heal`, LivingEntity, sends no packet); got {health:?}",
    );
}

/// A heal that changes health reaches the client exactly once — the
/// `doTick` gate's send (`ServerPlayer`), never an eager send
/// plus the gate's repeat of the same values.
#[test]
fn a_heal_sends_one_set_health() {
    let (mut srv, mut c, _watcher) = boot();
    srv.cmd(&format!("damage {BREAKER} 5 minecraft:generic"));
    c.sync(&mut srv, 4);
    let hp0 = srv.player(BREAKER).health;
    assert!(hp0 < 20.0, "setup damage never landed: {hp0}");
    c.clear_journal();

    let eid = srv.eid(BREAKER);
    beichen_server::gameplay::health::heal_player(&mut srv.server, eid, 3.0);
    c.sync(&mut srv, 4);

    let health = c.all::<wp::SetHealth>();
    assert_eq!(
        health.len(),
        1,
        "the heal's snapshot must arrive once, through the doTick gate; got {health:?}",
    );
    assert_eq!(health[0].health, hp0 + 3.0);
}

/// The `player_position` relative mask this branch fixes.
///
/// Vanilla puts the caller's `Relative` set on the wire verbatim
/// (`ServerGamePacketListenerImpl.teleport`), and the two callers
/// differ: `/teleport` with no rotation argument sends `Relative.ROTATION`
/// (X_ROT|Y_ROT = 24, `TeleportCommand.getRelatives`, `TeleportCommand`)
/// so the teleport does not fight the client's own look, while the 5-argument
/// `teleport(x, y, z, yRot, xRot)` overload `PlayerList.respawn` uses passes an
/// EMPTY set (`PlayerList`). Before this branch the port
/// hard-coded 0 on every `player_position`, which is the `death` packet_diff
/// DIFF (`oracle flags 24, ours 0`).
///
/// Asserted at the send function, because that is where the two callers meet:
/// the packet_diff `death` scenario proves the end-to-end result against a real
/// vanilla client, and this pins the value the fixed code hands the wire so a
/// refactor cannot quietly go back to 0.
#[test]
fn player_position_relatives_carry_the_callers_mask() {
    let (mut srv, mut c, _watcher) = boot();
    let want = wp::Relatives::X_ROT | wp::Relatives::Y_ROT;

    let sent = srv.server.teleport_with_relatives_for_test(
        srv.eid(BREAKER),
        mc_data::math::Vec3 { x: 5.5, y: 201.0, z: 5.5 },
        want,
    );
    assert_eq!(sent, want, "Relative.ROTATION (24) must reach the wire, not 0");
    c.sync(&mut srv, 2);

    let sent = srv.server.teleport_with_relatives_for_test(
        srv.eid(BREAKER),
        mc_data::math::Vec3 { x: 6.5, y: 201.0, z: 6.5 },
        0,
    );
    assert_eq!(sent, 0, "the respawn-style teleport sends an empty set");
    c.sync(&mut srv, 2);
}

/// The `/teleport` command with no rotation argument asks for
/// `Relative.ROTATION`; with an explicit rotation it asks for none. Asserted on
/// the command layer's own reply and mask, so a change to the parser's node
/// routing cannot silently drop the mask.
#[test]
fn slash_teleport_without_a_rotation_asks_for_rotation_relatives() {
    let (mut srv, _c, _watcher) = boot();
    let want = wp::Relatives::X_ROT | wp::Relatives::Y_ROT;
    let id = srv.eid(BREAKER);

    // No rotation argument -> Relative.ROTATION.
    let reply = srv.cmd(&format!("tp {BREAKER} 5 201 5"));
    assert!(reply.contains("Teleported"), "tp must succeed: {reply}");
    assert_eq!(
        srv.server.teleport_mask_for_test(id),
        want,
        "tp without a rotation argument must build Relative.ROTATION (24)",
    );

    // An explicit rotation -> no rotation relatives.
    srv.cmd(&format!("tp {BREAKER} 6 201 6 0 0"));
    assert_eq!(
        srv.server.teleport_mask_for_test(id),
        0,
        "tp with an absolute rotation argument must build an empty mask",
    );
}
