//! The End gateway and a thrown ender pearl.
//!
//! `EndGatewayBlock.entityInside` (`EndGatewayBlock`) puts every
//! `canUsePortal` entity into the gateway. A pearl's `onHit`
//! (`ThrownEnderpearl`) then teleports its OWNER to the pearl's
//! level and position — and when that position is the gateway block, the
//! destination vanilla uses is `TheEndGatewayBlockEntity.getPortalPosition`
//! i.e. the gateway's exit, not the gateway cell.
//!
//! **What the harness cannot reproduce, and why:** the pearl's own flight is
//! `ThrownEnderpearl.tick`'s projectile integration plus the `entityInside`
//! callback, and the port's `portal_tick` (which drives `entityInside`) is
//! invoked from the PLAYER tick loop (`server.rs:2893`) only — non-player
//! entities never run it. So a pearl here can never observe `entityInside`
//! itself. The narrowest seam that is still vanilla-meaningful is therefore
//! `pearl_teleport`'s destination choice: given a pearl landing at a gateway
//! block, does the owner end up at the gateway's exit? That is exactly the
//! branch `ThrownEnderpearl.onHit` delegates to, and the test drives it.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

fn boot_end() -> (TestServer, FakeClient, i32) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    let pid = srv.eid(N);
    // Move the player into the End FIRST, then build on the level the PLAYER
    // is actually on (`player_level`, not `level_by_dimension` — the harness
    // boots every dimension and only the player's matters here).
    let level = srv
        .server
        .level_by_dimension("minecraft:the_end")
        .expect("the end");
    if let Some(p) = srv.server.players.players.get_mut(&pid) {
        p.level = level;
        p.pos = mc_data::math::Vec3::new(3.5, 61.0, 3.5);
        p.gamemode = beichen_player::GAMEMODE_SURVIVAL;
    }
    let level = srv.server.player_level(pid);
    // The End has no chunks resident on a fresh boot: load the ones the gateway
    // and the exit land in, or `World::set_block` silently no-ops.
    for cp in [
        mc_data::math::ChunkPos::new(0, 0),
    ] {
        srv.server.level_mut(level).world.request_load(cp);
    }
    for _ in 0..400 {
        if srv.server.level(level).world.chunk(mc_data::math::ChunkPos::new(0, 0)).is_some() {
            break;
        }
        srv.tick();
    }
    assert!(
        srv.server.level(level).world.chunk(mc_data::math::ChunkPos::new(0, 0)).is_some(),
        "the End chunk loads before the test writes into it"
    );
    for x in -8..=8 {
        for z in -8..=8 {
            srv.server.level_mut(level).world.set_block(
                mc_data::math::BlockPos::new(x, 60, z),
                mc_data::block::state_from_name_and_props("minecraft:end_stone", &[]).unwrap(),
            );
            for y in 61..=72 {
                srv.server.level_mut(level).world.set_block(
                    mc_data::math::BlockPos::new(x, y, z),
                    mc_data::block::state_from_name_and_props("minecraft:air", &[]).unwrap(),
                );
            }
        }
    }
    srv.server.level_mut(level).world.set_block(
        mc_data::math::BlockPos::new(0, 64, 0),
        mc_data::block::state_from_name_and_props("minecraft:end_gateway", &[]).unwrap(),
    );
    c.sync(&mut srv, 4);
    (srv, c, pid)
}

/// A pearl landing in a gateway sends its owner to the gateway's EXIT.
///
/// The gateway's exit is seeded directly (`set_exit_position`):
/// creating one from scratch runs `findExitPosition`'s tall-block scan over
/// destination chunks, which is async IO and not what this test measures.
#[test]
fn a_pearl_in_a_gateway_carries_the_thrower_to_the_exit() {
    let (mut srv, _c, pid) = boot_end();
    let level = srv.server.player_level(pid);
    let gateway = mc_data::math::BlockPos::new(0, 64, 0);
    let exit_block = mc_data::math::BlockPos::new(6, 60, 6);
    {
        let world = &mut srv.server.level_mut(level).world;
        world.ensure_end_gateway(gateway);
        let gw = world
            .end_gateway_mut(gateway)
            .expect("the gateway block entity");
        gw.set_exit_position(exit_block, true);
    }
    let exit =
        beichen_server::gameplay::end_gateway::portal_position(&mut srv.server, level, gateway)
            .expect("the gateway resolves the seeded exit");
    assert_eq!(
        (exit.x, exit.z),
        (exit_block.x as f64 + 0.5, exit_block.z as f64 + 0.5),
        "exact_teleport gives `atBottomCenter(exitPortal)`"
    );

    // The gateway block is where the pearl lands — the seam reads exactly this
    // cell to decide the destination.
    let seq_before = srv.server.core.tick_count;
    assert_eq!(
        srv.server
            .level(level)
            .world
            .block_state(gateway)
            .block()
            .name(),
        "minecraft:end_gateway",
        "the pearl's landing cell is the gateway block"
    );
    let _ = seq_before;
    // The pearl lands IN the gateway block.
    beichen_server::gameplay::entities::pearl_landed_in_gateway_for_test(
        &mut srv.server,
        pid,
        mc_data::math::Vec3::new(0.5, 64.5, 0.5),
    );
    let after = srv
        .server
        .players.players
        .get(&pid)
        .map(|p| (p.pos.x, p.pos.y, p.pos.z))
        .expect("player");
    let to_exit =
        (after.0 - exit.x).powi(2) + (after.1 - exit.y).powi(2) + (after.2 - exit.z).powi(2);
    let to_gateway = (after.0 - 0.5).powi(2) + (after.1 - 64.5).powi(2) + (after.2 - 0.5).powi(2);
    assert!(
        to_exit < to_gateway,
        "the thrower goes to the gateway exit, not the gateway cell \
         (exit {exit:?}, player {after:?})"
    );
}

// ---------------------------------------------------------------------------
// The pearl teleport's `player_position` relative mask
// ---------------------------------------------------------------------------
//
// `ThrownEnderpearl.onHit` asks for `Relative.ROTATION` alone
// (`ThrownEnderpearl`):
//
//     player.teleport(new TeleportTransition(level, teleportPos, Vec3.ZERO,
//         0.0F, 0.0F, Relative.ROTATION, TeleportTransition.DO_NOTHING));
//
// `Relative.ROTATION` is `Y_ROT|X_ROT` (bits 3 and 4, `Relative`) and
// `Relative.pack` puts it on the wire as 0b1_1000 = **24**. 26.2
// passed `Relative.union(Relative.ROTATION, Relative.DELTA)`, i.e. 504.
//
// Oracle measurement (packet_diff `enderpearl`, dedicated 26.3 oracle on 25570,
// 2026-10-31): the pearl's `position` packet reads
// `{"x":…,"y":…,"z":…,"yRot":…,"xRot":…,"relatives":{"_value":24}}`; ours read
// 504.

/// The mask `pearl_teleport` passes to the teleport: 24, `Relative.ROTATION`.
#[test]
fn the_pearl_teleport_asks_for_rotation_only() {
    assert_eq!(
        beichen_server::gameplay::entities::pearl_teleport_relatives(),
        24,
        "Relative.ROTATION = Y_ROT|X_ROT = 0b1_1000 = 24 (Relative)"
    );
}

/// End to end through the real entity-hit path: a pearl owned by the player
/// lands on itself, and the `player_position` it produces carries flags 24 —
/// and, because ROTATION means "add to the current rotation", the 0/0 rotation
/// of the teleport leaves the player's yaw/pitch untouched.
#[test]
fn a_pearl_hit_teleports_with_rotation_relative_flags() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    let pid = srv.eid(N);
    // Give the client a known, non-zero rotation: `Relative.ROTATION` means the
    // packet carries a DELTA added to the current one, so a non-zero starting
    // rotation is what distinguishes it from an absolute 0/0 write.
    c.look_at(&mut srv, mc_data::math::Vec3::new(10.5, 201.0, 0.5));
    c.sync(&mut srv, 2);
    let (yaw0, pitch0) = (c.y_rot, c.x_rot);
    assert!(yaw0.abs() > 1.0 && pitch0.abs() > 1.0, "the client really turned: {yaw0} {pitch0}");

    // A pearl at the player's own feet, owned by the player.
    let pearl = srv.summon_eid("minecraft:ender_pearl", 0.5, 201.0, 0.5, "");
    if let Some(e) = srv.server.entity_of_mut(pearl) {
        e.owner = Some(pid);
    }
    let before = c.count_id(&srv, mc_protocol::packets::play_clientbound_world::PlayerPosition::ID);
    beichen_server::gameplay::entities::pearl_hit_entity_for_test(&mut srv.server, pearl);
    c.sync(&mut srv, 4);

    let posted_all: Vec<mc_protocol::packets::play_clientbound_world::PlayerPosition> = c
        .all::<mc_protocol::packets::play_clientbound_world::PlayerPosition>()
        .into_iter()
        .skip(before)
        .collect();
    assert!(
        !posted_all.is_empty(),
        "the pearl's onHit teleports its owner (`player_position`), flags seen: {:?}",
        posted_all.iter().map(|p| p.relatives.0).collect::<Vec<_>>()
    );
    assert!(
        posted_all.iter().any(|p| p.relatives.0 == 24),
        "the pearl teleport asks for Relative.ROTATION only (24), not 504 or 0; \
         flags seen: {:?}",
        posted_all.iter().map(|p| p.relatives.0).collect::<Vec<_>>()
    );
    let posted = posted_all
        .into_iter()
        .find(|p| p.relatives.0 == 24)
        .expect("the 24-flag teleport");
    assert_eq!(
        (posted.change.y_rot, posted.change.x_rot),
        (0.0, 0.0),
        "the pearl's teleport asks for 0/0 rotation and adds it to the current one"
    );
    c.sync(&mut srv, 2);
    assert_eq!(
        (c.y_rot, c.x_rot),
        (yaw0, pitch0),
        "a ROTATION-relative 0/0 delta leaves the player's view untouched"
    );
}
