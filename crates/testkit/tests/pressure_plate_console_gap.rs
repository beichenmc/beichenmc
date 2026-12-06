//! A console/RCON batch runs in the gap between two ticks (`MinecraftServer.waitUntilNextTick`,
//! `MinecraftServer`, which runs `runAllTasks`), and a `/tp` moves the player at the command
//! (`Entity.teleportSetPosition`, `Entity`; the client's accept only confirms it,
//! `ServerGamePacketListenerImpl.handleAcceptTeleportPacket`).
//!
//! So a plate placed under a standing player and the player moved away by the next command of the same batch
//! is never pressed: no tick runs between the placement and the move, and the player's tick
//! (`BasePressurePlateBlock.entityInside`) sees the new place. The oracle shows this 5/5 clean.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "GapP";

fn powered(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.block_state(pos).property("powered") == Some("true")
}

#[test]
fn a_plate_placed_under_a_standing_player_is_not_pressed_when_the_batch_moves_the_player_off() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    srv.wait_client_loaded(N);
    srv.tick_n(20);

    // The batch: the plate under the standing player, then the player moved away. The RCON client sends
    // each command once the previous one answered, so the batch is queued and runs in one gap.
    let plate = BlockPos::new(0, 201, 0);
    srv.queue_console("setblock 0 201 0 minecraft:stone_pressure_plate");
    srv.queue_console(&format!("tp {N} 4.5 201 4.5 0 0"));
    srv.gap();
    assert_eq!(
        srv.server.overworld().world.block_state(plate).block().name(),
        "minecraft:stone_pressure_plate",
        "the queued placement ran in the gap"
    );
    assert_eq!(srv.player_mut(N).pos.x, 4.5, "the move ran in the same gap");

    srv.tick_n(3);
    assert!(!powered(&srv, plate), "the player left the plate before any tick saw it: no press");
}

#[test]
fn a_console_teleport_moves_the_server_player_at_the_command_not_at_the_client_accept() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    srv.wait_client_loaded(N);

    // `tp` through the console, without the ACK the test seam applies: the position is already the new one.
    srv.cmd(&format!("tp {N} 4.5 201 4.5 0 0"));
    assert_eq!(srv.player_mut(N).pos.x, 4.5, "Entity.teleportSetPosition moves the player at the command");
    assert_eq!(srv.player_mut(N).pos.z, 4.5);
}
