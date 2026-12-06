//! Server-authoritative validation: the anti-fly kick, NaN/infinite positions,
//! and the movement gates.
//!
//! Vanilla anchors (`ServerGamePacketListenerImpl`):
//! - `clientIsFloating` is set by `handleMovePlayer` when a claim hovers without
//!   support, and `tick` kicks past
//!   `getMaximumFlyingTicks`.
//! - A non-finite position is rejected by `containsInvalidValues`
//!    before any collision work.
//! - `moved too quickly` allows 100 m/tick, 300 while gliding
//!   .
//! - `moved wrongly` is a 0.0625 residual² with a rollback
//!   .

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::{Encode, VarInt};
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "ValA";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn pos_packet(c: &FakeClient, x: f64, y: f64, z: f64, on_ground: bool) -> sb::MovePlayerPos {
    let _ = c;
    sb::MovePlayerPos { x, y, z, on_ground, horizontal_collision: false }
}

/// `getMaximumFlyingTicks` (`ServerGamePacketListenerImpl`):
/// `gravity < 1e-5 → i32::MAX`, else `ceil(80 * max(0.08/gravity, 1))`.
/// For an ordinary 0.08-gravity player that is exactly 80 ticks.
#[test]
fn the_floating_kick_budget_is_eighty_ticks_at_normal_gravity() {
    fn max_flying_ticks(gravity: f64) -> i32 {
        if gravity < 9.999999747378752e-6 {
            return i32::MAX;
        }
        (80.0 * (0.08 / gravity).max(1.0)).ceil() as i32
    }
    assert_eq!(max_flying_ticks(0.08), 80, "a normal player gets 80 ticks");
    assert_eq!(max_flying_ticks(0.16), 80, "lighter gravity is floored at 80");
    assert_eq!(
        max_flying_ticks(0.04),
        160,
        "half gravity doubles the budget (0.08/0.04 = 2)"
    );
    assert_eq!(
        max_flying_ticks(0.0),
        i32::MAX,
        "zero gravity is never kicked (items, marker entities)"
    );
}

/// A survival player who hovers for more than 80 ticks is disconnected with
/// `multiplayer.disconnect.flying`. Before that, nothing happens.
#[test]
fn hovering_too_long_kicks_a_survival_player() {
    let (mut srv, mut c) = boot();
    // Hover WELL above the platform: `noBlocksAround` must be true, and the
    // claim must not be on the ground (both are negations in the
    // `clientIsFloating` expression, `ServerGamePacketListenerImpl`).
    srv.tp(N, 0.5, 215.0, 0.5);
    // `allowFlight()` is the server's `allow-flight` property; the test
    // harness leaves it on, so switch it off to exercise the kick.
    srv.server.core.config.allow_flight = false;
    c.sync(&mut srv, 4);
    // Hover: claim a constant Y with `on_ground = false` while nothing is
    // around the box, which is what `clientIsFloating` keys on
    // (`noBlocksAround`).
    for _ in 0..40 {
        c.send(
            sb::MovePlayerPos::ID,
            &pos_packet(&c, c.pos.x, c.pos.y, c.pos.z, false),
        );
        srv.tick();
        c.pump(&mut srv);
        c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    }
    assert!(
        srv.server.find_player(N).is_some(),
        "40 ticks of hovering is under the 80-tick budget, the player stays"
    );

    // Now hold the hover well past the budget.
    let mut kicked = false;
    for _ in 0..120 {
        if srv.server.find_player(N).is_none() {
            kicked = true;
            break;
        }
        c.send(
            sb::MovePlayerPos::ID,
            &pos_packet(&c, c.pos.x, c.pos.y, c.pos.z, false),
        );
        srv.tick();
        c.pump(&mut srv);
        c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    }
    assert!(
        kicked,
        "hovering past 80 ticks must disconnect the player \
         (ServerGamePacketListenerImpl)"
    );
}

/// A creative player may hover forever: `mayfly` is one of the flag's
/// negations, so `clientIsFloating` is never set.
#[test]
fn a_creative_player_may_hover_indefinitely() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 4);
    for _ in 0..200 {
        c.send(
            sb::MovePlayerPos::ID,
            &pos_packet(&c, c.pos.x, c.pos.y, c.pos.z, false),
        );
        srv.tick();
        c.pump(&mut srv);
        c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    }
    assert!(
        srv.server.find_player(N).is_some(),
        "a creative (mayfly) player is never kicked for floating"
    );
}

/// A NaN position is rejected before it can poison the simulation
/// (`containsInvalidValues`): vanilla disconnects the player and
/// the play listener removes it on that tick, without crashing the tick loop.
#[test]
fn a_nan_position_kicks_without_killing_the_tick() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let at = srv.player(N).pos;
    c.send(sb::MovePlayerPos::ID, &pos_packet(&c, f64::NAN, at.y, at.z, true));
    c.until(&mut srv, "NaN movement disconnect", 20, |c| c.kicked.is_some());
    assert_eq!(c.kicked.as_deref(), Some("multiplayer.disconnect.invalid_player_movement"));
    assert!(srv.server.find_player(N).is_none(), "the NaN kick removes the player on the same tick");
}

/// `moved too quickly`: a claim further than 100 m/tick from the
/// first-good anchor is rejected and the player is snapped back. A claim just
/// inside the budget is accepted.
#[test]
fn a_teleport_far_past_the_budget_is_rejected() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let before = srv.player(N).pos;
    // 400 blocks in one packet is far past 100 m/tick.
    c.send(
        sb::MovePlayerPos::ID,
        &pos_packet(&c, before.x + 400.0, before.y, before.z, true),
    );
    srv.tick();
    c.pump(&mut srv);
    let after = srv.player(N).pos;
    assert!(
        (after.x - before.x).abs() < 2.0,
        "a 400-block jump must be refused and rolled back (ServerGamePacketListenerImpl); \
         {} -> {}",
        before.x,
        after.x
    );
}

/// `moved wrongly`: a residual over 0.0625² with the pre-move box
/// colliding rolls the player back. A small legal move is accepted.
#[test]
fn a_move_into_a_block_is_rolled_back() {
    let (mut srv, mut c) = boot();
    // A wall directly in the player's path.
    for y in 201..=202 {
        for z in -2..=2 {
            srv.cmd(&format!("setblock 2 {y} {z} minecraft:stone"));
        }
    }
    c.sync(&mut srv, 4);
    let before = srv.player(N).pos;
    // Claim a position INSIDE the wall.
    c.send(
        sb::MovePlayerPos::ID,
        &pos_packet(&c, 2.5, before.y, before.z, true),
    );
    srv.tick();
    c.pump(&mut srv);
    let after = srv.player(N).pos;
    assert!(
        after.x < 1.8,
        "moving into a solid wall must be refused (moved-wrongly / anything-new collision); \
         x {} -> {}",
        before.x,
        after.x
    );
}

/// `moved too quickly` has no spectator exemption: `shouldCheckPlayerMovement`
/// (`ServerGamePacketListenerImpl`) skips only the singleplayer
/// owner and a dimension change, and the check runs for every
/// player. A spectator's 400-block claim is rolled back like any other.
#[test]
fn a_spectator_claim_past_the_budget_is_rejected() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    c.sync(&mut srv, 4);
    let before = srv.player(N).pos;
    c.send(
        sb::MovePlayerPos::ID,
        &pos_packet(&c, before.x + 400.0, before.y, before.z, true),
    );
    srv.tick();
    c.pump(&mut srv);
    let after = srv.player(N).pos;
    assert!(
        (after.x - before.x).abs() < 2.0,
        "a spectator's 400-block jump must be rolled back (ServerGamePacketListenerImpl); \
         {} -> {}",
        before.x,
        after.x
    );
}

struct RawBody(Vec<u8>);

impl Encode for RawBody {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
}

/// The BMC-01 wire repro: a Survival player sends `SetCreativeModeSlot` with
/// 250,000 recursive `hiddenEffect` Details boxes in `potion_contents`.
/// `Server::route_packet` decodes before the Creative-mode check
/// (`server.rs:1960-1980`, `gameplay/inventory.rs:97-100`), so this must fail as
/// a decode error rather than overflow the tick thread's stack — and, like
/// vanilla, the fault ends the connection: `PacketDecoder.decode` throws and
/// `Connection.exceptionCaught` sends `disconnect.genericReason`
/// (`PacketDecoder`, `Connection`). The client had
/// already predicted the creative write, so a silent drop would leave it stale.
#[test]
fn netcrash_deep_hidden_effect_creative_slot_decode_fault_disconnects_without_crashing() {
    let (mut srv, mut c) = boot();
    assert_eq!(
        srv.server.players.players.get(&c.eid).expect("joined player").gamemode,
        beichen_player::GAMEMODE_SURVIVAL,
    );

    let mut potion = vec![0, 0, 1, 0]; // no potion/color, one effect, effect id 0
    for _ in 0..250_000 {
        potion.extend_from_slice(&[0, 0, 0, 0, 0, 1]); // Details + hiddenEffect = present
    }
    potion.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0]); // final Details + no custom name

    let mut body = Vec::new();
    body.extend_from_slice(&36i16.to_be_bytes()); // slot_num
    body.extend_from_slice(&[1, 1]); // count = 1, item id = 1
    body.extend_from_slice(&[1, 0]); // one added component, no removals
    VarInt(53).encode(&mut body); // minecraft:potion_contents
    VarInt(potion.len() as i32).encode(&mut body);
    body.extend_from_slice(&potion);

    c.send(sb::SetCreativeModeSlot::ID, &RawBody(body));
    c.until(&mut srv, "deep creative decode fault", 20, |c| c.kicked.is_some());
    assert_eq!(c.kicked.as_deref(), Some("disconnect.genericReason"));
    assert!(!srv.server.players.players.contains_key(&c.eid), "the fault removes the player");
}

/// A shallow `SetCreativeModeSlot` decode fault is the count rule from the other
/// side: `count = 100` fails the persistent 1..99 range
/// (`ItemStack`) inside the packet codec, which is a connection
/// fault in vanilla (`ServerboundSetCreativeModeSlotPacket`,
/// `PacketDecoder`, `Connection`). Geyser's creative
/// translator applies the same write locally, so dropping it would desync the
/// client's inventory; the disconnect is the authoritative correction.
#[test]
fn creative_slot_count_over_max_disconnects_with_vanillas_fault_reason() {
    use mc_protocol::text::{TextArg, TextContent};

    let (mut srv, mut c) = boot();
    let mut body = Vec::new();
    body.extend_from_slice(&36i16.to_be_bytes()); // slot_num
    body.extend_from_slice(&[100, 1]); // count = 100 (outside 1..99), item id = 1
    body.extend_from_slice(&[0, 0]); // empty patch
    c.send(sb::SetCreativeModeSlot::ID, &RawBody(body));

    c.until(&mut srv, "creative count decode fault", 20, |c| c.kicked.is_some());
    // `Connection.exceptionCaught`: `Component.translatable("disconnect.genericReason",
    // "Internal Exception: " + cause)` (`Connection`), whose en_us
    // pattern is `"%s"`; `plain()` keeps only the key, so read the component.
    let text = c.kicked_text.as_ref().expect("play disconnect component");
    match &text.content {
        TextContent::Translatable { key, args, .. } => {
            assert_eq!(key, "disconnect.genericReason");
            assert_eq!(args.len(), 1, "one `Internal Exception` argument, like vanilla");
            // `Component.translatable(key, String)` keeps a String argument
            // primitive: `TranslatableContents.ARG_CODEC` decodes
            // `PRIMITIVE_ARG_CODEC` first (`TranslatableContents`).
            let TextArg::Primitive(mc_nbt::Tag::String(message)) = &args[0] else {
                panic!("arg is not a primitive string: {:?}", args[0])
            };
            assert!(message.starts_with("Internal Exception: "), "message = {message}");
            assert!(message.contains("99"), "the rejected bound is named: {message}");
        }
        other => panic!("expected a translatable reason, got {other:?}"),
    }
    assert!(!srv.server.players.players.contains_key(&c.eid), "the fault removes the player");
}

/// BMC-04's live repro: five play clients answer `KeepAlive` with an id that
/// was never issued, read the play `Disconnect`, and keep their TCP write
/// halves open. `ServerCommonPacketListenerImpl.handleKeepAlive`
/// (`ServerCommonPacketListenerImpl`) ends the connection;
/// `Connection.handleDisconnection` (`Connection`) must then run
/// once, without waiting for the peer's FIN.
#[test]
fn five_invalid_keepalives_release_half_open_connections() {
    let mut srv = TestServer::new().expect("boot test server");
    let mut clients: Vec<_> = (0..5)
        .map(|n| FakeClient::connect(&mut srv, &format!("HalfOpen{n}")))
        .collect();
    assert_eq!(srv.shared().conns.lock().len(), 5, "all five clients are admitted");

    for c in &mut clients {
        c.send(sb::KeepAlive::ID, &sb::KeepAlive { id: 999_999_999 });
    }
    for c in &mut clients {
        c.until(&mut srv, "invalid keepalive disconnect", 20, |c| c.kicked.is_some());
        assert_eq!(c.kicked.as_deref(), Some("disconnect.timeout"));
    }

    // Deliberately do not call `quit`: these client tasks keep their write
    // halves open, exactly like the audit's raw sockets after the kick.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !srv.shared().conns.lock().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "{} half-open connection(s) leaked after the server wrote Disconnect",
            srv.shared().conns.lock().len()
        );
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// A play-side kick removes the player on the same tick, as vanilla's
/// `ServerGamePacketListenerImpl.onDisconnect` → `removePlayerFromWorld`
/// (`ServerGamePacketListenerImpl`) does. Otherwise the
/// half-open client can keep dispatching play packets until keepalive expiry.
#[test]
fn invalid_keepalive_removes_half_open_player_before_socket_close() {
    let mut srv = TestServer::new().expect("boot test server");
    let mut c = FakeClient::connect(&mut srv, "HalfOpenRemoved");
    let eid = c.eid;
    assert!(srv.server.players.players.contains_key(&eid));
    c.send(sb::KeepAlive::ID, &sb::KeepAlive { id: 999_999_999 });
    c.until(&mut srv, "invalid keepalive disconnect", 20, |c| c.kicked.is_some());
    assert!(
        !srv.server.players.players.contains_key(&eid),
        "the kicked player remains dispatchable while its socket is half-open"
    );
}

/// BMC-52: `handleUseItem` snaps through `Entity.setYRot`/`setXRot`, which
/// discard non-finite values instead of disconnecting
/// (`ServerGamePacketListenerImpl`;
/// `Entity`). Finite yaw is wrapped and
/// pitch is clamped by `absSnapRotationTo` (`Entity`).
#[test]
fn use_item_discards_nonfinite_rotation_and_wraps_finite_values() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.give(N, "stick", 1);
    c.hold(&mut srv, "stick");
    srv.player_mut(N).y_rot = 10.0;
    srv.player_mut(N).x_rot = -20.0;

    for (sequence, (y_rot, x_rot, want_y, want_x)) in [
        (0, (f32::NAN, 23.0, 10.0, 23.0)),
        (1, (45.0, f32::NAN, 45.0, 23.0)),
        (2, (f32::NEG_INFINITY, f32::INFINITY, 45.0, 23.0)),
        (3, (720.0, 120.0, 0.0, 90.0)),
        (4, (-720.0, -120.0, 0.0, -90.0)),
    ] {
        c.send(
            sb::UseItem::ID,
            &sb::UseItem { hand: 0, sequence, y_rot, x_rot },
        );
        c.sync(&mut srv, 1);
        assert!(c.kicked.is_none(), "UseItem must not kick for a non-finite rotation");
        let p = srv.player(N);
        assert_eq!((p.y_rot, p.x_rot), (want_y, want_x), "packet rotation {y_rot:?}/{x_rot:?}");
        assert!(p.y_rot.is_finite() && p.x_rot.is_finite(), "rotation stayed finite");
    }
}
