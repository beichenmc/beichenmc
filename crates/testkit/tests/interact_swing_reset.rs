//! `ServerGamePacketListenerImpl.handleUseItemOn` (`ServerGamePacketListenerImpl`)
//! swings through `swingAndResetAttackStrength` (`ServerPlayer`) when the
//! block use returns `SUCCESS`. The ticker is reset only when that swing starts:
//! - an accepted block-use swing resets a charged attack-strength ticker;
//! - a block-use swing refused by `SwingState.startIfAble` (`LivingEntity`)
//!   leaves the ticker charged, and the block is still placed.
//!
//! The use goes through `blocks::handle_use_item_on` with no game tick between the
//! swing and its check, as `punch_swing.rs` does for `combat::handle_punch`.

use beichen_server::gameplay::{blocks, combat};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::BlockHitResult;

const N: &str = "ResetBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.give(N, "stone", 64);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "stone");
    c.sync(&mut srv, 2);
    (srv, c)
}

/// Stone clicked on the top face of the platform block at `(x, 200, z)`, placed at
/// `(x, 201, z)`. The server runs the use directly; no tick is driven.
fn use_stone(srv: &mut TestServer, x: i32, z: i32) {
    let eid = srv.eid(N);
    let hit = BlockHitResult {
        pos: BlockPos::new(x, 200, z),
        direction: 1,
        cursor: Vec3 { x: 0.5, y: 0.0, z: 0.5 },
        inside: false,
        world_border_hit: false,
    };
    blocks::handle_use_item_on(&mut srv.server, eid, hit, 1, 0);
}

fn set_ticker(srv: &mut TestServer, value: i32) {
    let eid = srv.eid(N);
    srv.server
        .players.players
        .get_mut(&eid)
        .expect("user")
        .attack_strength_ticks = value;
}

#[test]
fn an_accepted_block_use_swing_resets_a_charged_ticker() {
    let (mut srv, _c) = boot();
    set_ticker(&mut srv, 100);
    use_stone(&mut srv, 3, 3);
    assert_eq!(
        srv.block_name(BlockPos::new(3, 201, 3)),
        "minecraft:stone",
        "the block use places the stone"
    );
    assert!(
        srv.player(N).swing_state.duration.is_some(),
        "the placement starts a swing (no swing is running)"
    );
    assert_eq!(
        srv.player(N).attack_strength_ticks,
        0,
        "an accepted swing resets the ticker (ServerPlayer.swingAndResetAttackStrength)"
    );
}

#[test]
fn a_block_use_swing_refused_by_the_running_swing_keeps_the_ticker() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);

    // Tick T: a punch starts a swing; ticks = 0 when it is accepted.
    combat::handle_punch(&mut srv.server, eid);
    // Tick T+1 (ticks = 1, inside the refusal window ticks 1..=duration/2).
    srv.tick_n(1);
    let ticks_before = srv.player(N).swing_state.ticks;
    set_ticker(&mut srv, 100);

    // Inside the player's block reach (`block_interaction_range` 4.5 + the 1.0
    // gate buffer); the point here is the swing, not the reach.
    use_stone(&mut srv, 4, 0);

    assert_eq!(
        srv.block_name(BlockPos::new(4, 201, 0)),
        "minecraft:stone",
        "a refused swing does not stop the placement"
    );
    assert_eq!(
        srv.player(N).swing_state.ticks,
        ticks_before,
        "the running swing was not restarted (LivingEntity)"
    );
    assert_eq!(
        srv.player(N).attack_strength_ticks,
        100,
        "a refused swing leaves the ticker charged (startIfAble decides the reset)"
    );
}
