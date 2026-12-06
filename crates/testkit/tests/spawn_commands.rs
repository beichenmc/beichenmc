//! `/setworldspawn` and `/spawnpoint` on the live server (vanilla `SetWorldSpawnCommand` and
//! `SetSpawnCommand`, 26.2): the overworld spawn lives in `level.dat` and is broadcast only when
//! it changes (`MinecraftServer.setRespawnData`, MinecraftServer); `RespawnData.of` wraps the
//! yaw and clamps the pitch (LevelData); `/spawnpoint` stores a forced respawn per target with
//! no chat line (`setRespawnPosition(config, false)`); its player-only target selector fails when empty.
//! Every command runs through `TestServer::cmd`, the real dispatcher.

use beichen_player::RespawnConfig;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::{Text, TextContent};
use mc_protocol::Identifier;

const A: &str = "SpA";
const B: &str = "SpB";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    a.sync(&mut srv, 3);
    let mut b = FakeClient::connect(&mut srv, B);
    b.sync(&mut srv, 3);
    a.sync(&mut srv, 3);
    (srv, a, b)
}

/// `(pos, yaw, pitch)` of the overworld spawn as `level.dat` holds it.
fn overworld_spawn(srv: &TestServer) -> (BlockPos, f32, f32) {
    let dat = &srv.server.overworld().world.level_dat;
    (dat.spawn, dat.spawn_yaw, dat.spawn_pitch)
}

fn translation_key(t: &Text) -> Option<&str> {
    match &t.content {
        TextContent::Translatable { key, .. } => Some(key.as_str()),
        _ => None,
    }
}

#[test]
fn setworldspawn_stores_the_overworld_spawn_and_broadcasts_only_on_change() {
    let (mut srv, mut a, _b) = boot();

    // The console source stands at the current world spawn with zero rotation
    // (`MinecraftServer.createCommandSourceStack`: `Vec3.atLowerCornerOf(getRespawnData().pos())`, `Vec2.ZERO`),
    // so a bare `setworldspawn` re-stores that block with zero angles. The success line quotes the stored
    // yaw/pitch and the source dimension (SetWorldSpawnCommand).
    let (start, _, _) = overworld_spawn(&srv);
    assert_eq!(
        srv.cmd("setworldspawn"),
        format!("Set the world spawn point to {}, {}, {} [0.0, 0.0] in minecraft:overworld", start.x, start.y, start.z)
    );
    assert_eq!(overworld_spawn(&srv), (start, 0.0, 0.0));

    // `RespawnData.of` (LevelData): 540 wraps to -180, and a pitch of 120 clamps to 90.
    assert_eq!(
        srv.cmd("setworldspawn 10 70 -20 540 120"),
        "Set the world spawn point to 10, 70, -20 [-180.0, 90.0] in minecraft:overworld"
    );
    assert_eq!(overworld_spawn(&srv), (BlockPos::new(10, 70, -20), -180.0, 90.0));
    a.until(&mut srv, "default spawn packet for the change", 60, |c| {
        c.all::<wp::SetDefaultSpawnPosition>().iter().any(|p| p.respawn.global_pos.pos == BlockPos::new(10, 70, -20))
    });
    let packet = a
        .all::<wp::SetDefaultSpawnPosition>()
        .into_iter()
        .find(|p| p.respawn.global_pos.pos == BlockPos::new(10, 70, -20))
        .expect("spawn packet");
    assert_eq!(packet.respawn.global_pos.dimension, Identifier::vanilla("overworld"));
    assert_eq!((packet.respawn.yaw, packet.respawn.pitch), (-180.0, 90.0));

    // Setting the same spawn again is not a change: the line still prints, but nothing is re-broadcast
    // (MinecraftServer compares the `RespawnData`).
    let sent = a.all::<wp::SetDefaultSpawnPosition>().len();
    assert_eq!(
        srv.cmd("setworldspawn 10 70 -20 540 120"),
        "Set the world spawn point to 10, 70, -20 [-180.0, 90.0] in minecraft:overworld"
    );
    a.sync(&mut srv, 10);
    assert_eq!(a.all::<wp::SetDefaultSpawnPosition>().len(), sent, "unchanged spawn must not be re-broadcast");

    // A player who joins later is sent the stored spawn with its angles (`ServerPlayer` login path).
    let mut late = FakeClient::connect(&mut srv, "SpC");
    late.sync(&mut srv, 5);
    assert!(
        late.all::<wp::SetDefaultSpawnPosition>()
            .iter()
            .any(|p| p.respawn.global_pos.pos == BlockPos::new(10, 70, -20) && (p.respawn.yaw, p.respawn.pitch) == (-180.0, 90.0)),
        "join must carry the level.dat spawn angles"
    );

    // `BlockPosArgument.getSpawnablePos` (BlockPosArgument): outside the spawnable bounds is rejected
    // and the spawn is untouched.
    assert_eq!(srv.cmd("setworldspawn 30000000 64 0"), "That position is outside the allowed boundaries");
    assert_eq!(overworld_spawn(&srv), (BlockPos::new(10, 70, -20), -180.0, 90.0));
}

#[test]
fn spawnpoint_forces_each_target_respawn_silently_and_reports_it() {
    let (mut srv, mut a, mut b) = boot();

    // One target: the single-player line with the target's display name (SetSpawnCommand).
    assert_eq!(
        srv.cmd(&format!("spawnpoint {A} 5 70 5 45 0")),
        "Set spawn point to 5, 70, 5 [45.0, 0.0] in minecraft:overworld for SpA"
    );
    assert_eq!(
        srv.player(A).respawn_point.clone(),
        Some(RespawnConfig {
            pos: BlockPos::new(5, 70, 5),
            dimension: "minecraft:overworld".into(),
            angle: 45.0,
            pitch: 0.0,
            forced: true,
        })
    );
    // `setRespawnPosition(config, false)` sends no "set spawn" line to the target (ServerPlayer).
    a.sync(&mut srv, 5);
    assert!(
        !a.all::<up::SystemChat>().iter().any(|l| translation_key(&l.content) == Some("block.minecraft.set_spawn")),
        "/spawnpoint must not announce the spawn to the target"
    );

    // Several targets, rotation wraps and clamps per `Mth.wrapDegrees` / `Mth.clamp` (SetSpawnCommand).
    assert_eq!(
        srv.cmd("spawnpoint @a 1 2 3 200 100"),
        "Set spawn point to 1, 2, 3 [-160.0, 90.0] in minecraft:overworld for 2 players"
    );
    for name in [A, B] {
        assert_eq!(
            srv.player(name).respawn_point.clone(),
            Some(RespawnConfig {
                pos: BlockPos::new(1, 2, 3),
                dimension: "minecraft:overworld".into(),
                angle: -160.0,
                pitch: 90.0,
                forced: true,
            }),
            "{name} respawn point"
        );
    }

    // An explicit selector that matches nobody is an error, and nothing changes (`EntityArgument.getPlayers`).
    assert_eq!(srv.cmd("spawnpoint Nobody 9 9 9"), "No player was found");
    assert_eq!(srv.player(A).respawn_point.as_ref().map(|r| r.pos), Some(BlockPos::new(1, 2, 3)));
    a.sync(&mut srv, 3);
    b.sync(&mut srv, 3);
}
