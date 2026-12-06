//! A right-click cannot reach an entity in another dimension.
//!
//! Vanilla: `ServerGamePacketListenerImpl.handleInteract` (`ServerGamePacketListenerImpl-`)
//! resolves its target with `level.getEntityOrPart(packet.entityId())` in the player's own level
//! . An id from another level is not found, so the packet does nothing.
//!
//! The port resolved the target through the global entity lookup (`Server::entity_of`), so a player
//! in the Nether could put a helmet on an armour stand that stood at the same xyz in the Overworld.
//! The same-level control below shows the fixture takes the helmet when the levels match.

use beichen_player::entity::living::SLOT_HEAD;
use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "InteractOLvl";
const NETHER: LevelId = LevelId(1);
/// The shared xyz of the cross-level pair (the player's feet and the stand's feet).
const SPOT: (f64, f64, f64) = (2.5, 101.0, 0.5);

/// A stone floor with an air room above it in the Nether, around the origin. The chunk is
/// force-loaded so the level stays ticked and resident while the player is there.
fn nether_floor(srv: &mut TestServer) {
    let chunk = mc_data::math::ChunkPos::new(0, 0);
    srv.server.level_mut(NETHER).world.request_load(chunk);
    srv.tick_until("the nether chunk is resident", beichen_testkit::IO_WAIT_TICKS, |s| {
        s.level(NETHER).world.chunks.contains_key(&chunk)
    });
    let out = srv.cmd("execute in minecraft:the_nether run forceload add 0 0 15 15");
    assert!(!out.contains("Failed") && !out.contains("Unknown"), "forceload: {out}");
    for cmd in [
        "execute in minecraft:the_nether run fill 0 100 0 15 100 15 minecraft:stone",
        "execute in minecraft:the_nether run fill 0 101 0 15 116 15 minecraft:air",
    ] {
        let out = srv.cmd(cmd);
        assert!(out.contains("filled"), "nether floor must land: {cmd} -> {out}");
    }
}

/// A survival player on the overworld platform holding an iron helmet, with the spawner off.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("clear {N}"));
    srv.cmd("gamerule spawn_mobs false");
    srv.give(N, "iron_helmet", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "iron_helmet");
    c.sync(&mut srv, 2);
    (srv, c)
}

/// The helmet slot of a stand, or `None` when it is empty.
fn head(srv: &TestServer, eid: i32) -> Option<String> {
    let e = srv.server.entity_of(eid).expect("stand");
    let EntData::ArmorStand { equipment, .. } = &e.data else { panic!("not a stand") };
    (!equipment[SLOT_HEAD].is_empty()).then(|| equipment[SLOT_HEAD].item.name().to_string())
}

/// Control: a right-click from the same level puts the held helmet on the stand.
#[test]
fn control_a_stand_in_the_same_level_takes_the_helmet() {
    let (mut srv, mut c) = boot();
    let stand = srv.summon_eid("minecraft:armor_stand", SPOT.0, 201.0, SPOT.2, "{}");
    c.interact_entity_from_here(&mut srv, stand, 0);
    assert_eq!(head(&srv, stand).as_deref(), Some("minecraft:iron_helmet"), "the same-level click lands");
}

/// A player in the Nether cannot put a helmet on an armour stand that stands in the Overworld at
/// the same xyz: the packet's id is not in the player's level, so nothing changes.
#[test]
fn a_player_in_the_nether_cannot_interact_with_an_overworld_stand_at_the_same_xyz() {
    let (mut srv, mut c) = boot();
    nether_floor(&mut srv);
    let stand = srv.summon_eid("minecraft:armor_stand", SPOT.0, SPOT.1, SPOT.2, "{}");
    let eid = srv.eid(N);
    srv.server
        .change_level(eid, NETHER, Vec3::new(SPOT.0, SPOT.1, SPOT.2), 0.0, 0.0);
    c.sync(&mut srv, 10);
    assert_eq!(srv.player(N).level, NETHER, "the player stands in the Nether");

    c.interact_entity_from_here(&mut srv, stand, 0);

    assert_eq!(head(&srv, stand), None, "an id from another level is not found: the stand stays bare");
}
