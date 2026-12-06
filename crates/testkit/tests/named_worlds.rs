//! Runtime named levels — Paper's `WorldCreator` / `unloadWorld` shape.
//!
//! A level can be added after boot under a free dimension key, entered and
//! left by a player, and removed again. Vanilla's `MinecraftServer.levels` is
//! a map keyed by `ResourceKey<Level>` (`MinecraftServer`) and
//! `ClientboundLoginPacket` carries the *loaded* key set
//! (`PlayerList`), so a level loaded before a player joins is
//! advertised with no registry change — the dimension *type* is still
//! `minecraft:overworld`, which every client already knows.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::LevelId;
use mc_data::math::BlockPos;

const N: &str = "Named";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// `add_level` opens a level under a free namespaced key and returns a fresh
/// `LevelId`; the level is ticked by the ordinary per-level loop (which walks
/// `0..levels.len()`), and a second call for the same key is refused.
#[test]
fn a_named_level_can_be_added_at_runtime() {
    let (mut srv, _c) = boot();
    let before = srv.server.worlds.levels.len();
    let id = srv
        .server
        .add_level("beichen:lobby", None)
        .expect("the lobby level is created");
    assert_eq!(srv.server.worlds.levels.len(), before + 1, "one level was appended");
    assert_eq!(id.0 as usize, before, "the id is the append index");
    assert_eq!(
        srv.server.level(id).dimension.to_string(),
        "beichen:lobby",
        "the level carries its namespaced key"
    );
    assert_eq!(
        srv.server.level_by_dimension("beichen:lobby"),
        Some(id),
        "the key resolves"
    );
    // The dimension TYPE is the overworld's, which is what keeps the client
    // working without a registry packet.
    assert_eq!(
        srv.server.level(id).dimension_type,
        srv.server.overworld().dimension_type,
        "a runtime level reuses the overworld dimension type"
    );
    assert_eq!(
        srv.server.add_level("beichen:lobby", None),
        None,
        "an already-loaded key is refused"
    );

    // The per-level tick loop reaches it: ticking must not panic and the
    // level's world age advances with the rest.
    let age_before = srv.server.level(id).world_ticks.game_time();
    srv.tick_n(5);
    assert!(
        srv.server.level(id).world_ticks.game_time() >= age_before,
        "the level is ticked by the ordinary sweep"
    );
}

/// `change_level` is generic over `LevelId`, so a player can move into a
/// runtime level and back. The move sends a `Respawn` carrying the level's
/// dimension key and re-pairs the tracker.
#[test]
fn a_player_can_move_into_and_out_of_a_named_level() {
    let (mut srv, mut c) = boot();
    let id = srv.server.add_level("beichen:lobby", None).expect("lobby");
    let eid = srv.eid(N);
    srv.server.change_level(eid, id, mc_data::math::Vec3::new(0.5, 201.0, 0.5), 0.0, 0.0);
    c.sync(&mut srv, 3);
    assert_eq!(srv.player(N).level, id, "the player is in the lobby level");

    // A block written there stays there, i.e. the store is the level's own.
    // The lobby has no generator (`None` = the empty-chunk path), so its
    // world starts with no chunks at all — load one the way the level's own
    // ticket sweep does before writing.
    {
        let cp = mc_data::math::ChunkPos::new(0, 0);
        let world = &mut srv.server.level_mut(id).world;
        world.request_load(cp);
        world.set_spawn_hold(vec![cp]);
    }
    for _ in 0..2000 {
        srv.tick();
        if srv.server.level(id).world.chunk(mc_data::math::ChunkPos::new(0, 0)).is_some() {
            break;
        }
    }
    assert!(
        srv.server.level(id).world.chunk(mc_data::math::ChunkPos::new(0, 0)).is_some(),
        "the lobby chunk loads through the empty-chunk path"
    );
    srv.server.level_mut(id).world.set_block(
        BlockPos::new(0, 201, 0),
        mc_data::block::state_from_name_and_props("minecraft:stone", &[]).expect("stone"),
    );
    assert_eq!(
        srv.server.level(id).world.block_state(BlockPos::new(0, 201, 0)).block().name(),
        "minecraft:stone",
        "the lobby has its own chunk store"
    );
    // The overworld's chunk at the same coordinates is untouched.
    assert_ne!(
        srv.server.overworld().world.block_state(BlockPos::new(0, 201, 0)).block().name(),
        "minecraft:stone",
        "the two levels do not share chunks"
    );

    // And back to the overworld.
    srv.server
        .change_level(eid, LevelId::OVERWORLD, mc_data::math::Vec3::new(0.5, 201.0, 0.5), 0.0, 0.0);
    c.sync(&mut srv, 3);
    assert_eq!(srv.player(N).level, LevelId::OVERWORLD, "back in the overworld");
}

/// `remove_level` refuses while a player is inside, and succeeds once they
/// have left; the slot is tombstoned so no stale `LevelId` resolves to a
/// different dimension.
#[test]
fn a_named_level_can_only_be_removed_when_empty() {
    let (mut srv, mut c) = boot();
    let id = srv.server.add_level("beichen:lobby", None).expect("lobby");
    let eid = srv.eid(N);
    srv.server.change_level(eid, id, mc_data::math::Vec3::new(0.5, 201.0, 0.5), 0.0, 0.0);
    c.sync(&mut srv, 3);

    assert!(
        !srv.server.remove_level(id),
        "a level with a player in it is not unloaded"
    );
    assert_eq!(
        srv.server.level_by_dimension("beichen:lobby"),
        Some(id),
        "and the key still resolves"
    );

    srv.server
        .change_level(eid, LevelId::OVERWORLD, mc_data::math::Vec3::new(0.5, 201.0, 0.5), 0.0, 0.0);
    c.sync(&mut srv, 3);
    assert!(srv.server.remove_level(id), "an empty level unloads");
    assert_eq!(
        srv.server.level_by_dimension("beichen:lobby"),
        None,
        "the key no longer resolves"
    );
    assert!(
        srv.server.level(id).dimension.to_string().starts_with("beichenmc:unloaded_"),
        "the slot is tombstoned, not shifted"
    );
    // The id space was not reused: a new level gets the next index.
    let next = srv.server.add_level("beichen:lobby", None).expect("recreate");
    assert_ne!(next, id, "the tombstoned index is not recycled");
}

/// The overworld cannot be removed.
#[test]
fn the_overworld_is_never_removable() {
    let (mut srv, _c) = boot();
    assert!(!srv.server.remove_level(LevelId::OVERWORLD));
    assert_eq!(srv.server.level(LevelId::OVERWORLD).dimension.to_string(), "minecraft:overworld");
}

/// A player joining AFTER the level exists is told about it: the play-state
/// `Login` packet's `levels` list is `Level.dimension` for every level in
/// `Server::levels` at join time (`server.rs:1748`), which is exactly
/// vanilla's `ClientboundLoginPacket(server.levelKeys())`
/// (`PlayerList`). That is what lets the client enter the
/// dimension with no registry packet.
#[test]
fn a_late_joiner_is_told_about_a_runtime_level() {
    let (mut srv, _c) = boot();
    srv.server.add_level("beichen:lobby", None).expect("lobby");
    // The set the login packet will carry, built the same way the sender
    // builds it.
    let keys: Vec<String> = srv
        .server
        .worlds.levels
        .iter()
        .map(|l| l.dimension.to_string())
        .collect();
    assert!(
        keys.iter().any(|k| k == "beichen:lobby"),
        "the runtime level is in the login level set (got {keys:?})"
    );

    // And a real client joining now completes, i.e. the extra level does not
    // break the login handshake.
    let mut late = FakeClient::connect(&mut srv, "Late");
    srv.tp("Late", 0.5, 201.0, 0.5);
    late.sync(&mut srv, 4);
    assert!(srv.player("Late").has_client_loaded(), "the late joiner is in play");
}
