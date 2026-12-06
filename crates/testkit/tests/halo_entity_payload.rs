//! A ring-support chunk's generated entities reach the level (end-to-end).
//!
//! The unit tests in `beichen-world`'s `state::halo_entity_handover` pin the
//! hand-over at `install_resident`. This file proves the live server actually
//! instantiates what that install reports: a generator payload for a
//! ring-support chunk must end up in `Level::entities`.
//!
//! Vanilla: `ChunkMap.postLoadProtoChunk` →
//! `ServerLevel.addWorldGenChunkEntities` loads a proto chunk's entities at
//! generation status `FULL`; `PersistentEntitySectionManager.updateChunkStatus`
//! only moves them between HIDDEN/TRACKED/TICKING, so a FULL-but-not-ticking
//! chunk holds live entities that do not tick.
//!
//! Kept deliberately small: the server starts on the real generator with a
//! 3×3 spawn hold, and the payload is injected into the entity slot of a
//! chunk that is ring support — the exact state a completing 3×3 installs.

use beichen_server::gameplay::entities;
use beichen_testkit::TestServer;
use beichen_world::state::EntityChunkState;
use mc_data::math::{BlockPos, ChunkPos};

const BOT: &str = "HaloEnt";

/// The compound `MineShaftCorridor.createChest` adds
/// (`MineshaftPieces`).
fn cart_payload(seed: i64) -> mc_nbt::Compound {
    let mut tag = mc_nbt::Compound::new();
    tag.insert("id", mc_nbt::Tag::String("minecraft:chest_minecart".into()));
    tag.insert(
        "LootTable",
        mc_nbt::Tag::String("minecraft:chests/abandoned_mineshaft".into()),
    );
    tag.insert("LootTableSeed", mc_nbt::Tag::Long(seed));
    tag.insert(
        "Pos",
        mc_nbt::Tag::List(mc_nbt::List::from_vec(vec![
            mc_nbt::Tag::Double(0.5),
            mc_nbt::Tag::Double(201.0),
            mc_nbt::Tag::Double(0.5),
        ])),
    );
    tag
}

/// A payload queued on a chunk of the live world is instantiated into the
/// level's entity store by the same install path every resident chunk takes.
#[test]
fn a_queued_generated_payload_becomes_a_live_entity() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let pos = ChunkPos::new(0, 0);
    assert!(
        srv.server.overworld().world.chunks.contains_key(&pos),
        "the platform chunk is resident"
    );
    srv.server
        .overworld_mut()
        .world
        .entity_chunks
        .insert(pos, EntityChunkState::Loaded(vec![cart_payload(4242)]));
    // The same call `Server::on_ready_chunk` makes for every `ReadyChunk`
    // whose `entities` is `Some`.
    let payload = srv
        .server
        .overworld_mut()
        .world
        .take_entities(pos)
        .unwrap_or_default();
    let n = srv.server.instantiate_entity_chunk(
        beichen_server::level::LevelId::OVERWORLD,
        pos,
        payload,
    );
    assert_eq!(n, 1, "one entity instantiated");
    let cart = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:chest_minecart")
        .map(|e| e.eid)
        .expect("the cart is in the level's entity store");
    let (table, seed) = match &srv.server.entity_of(cart).expect("cart").data {
        beichen_player::entity::store::EntData::Minecart(m) => {
            (m.loot_table.clone(), m.loot_table_seed)
        }
        _ => panic!("not a cart"),
    };
    assert_eq!(table.as_deref(), Some("minecraft:chests/abandoned_mineshaft"));
    assert_eq!(seed, 4242);
}

/// The cart is loaded but inert until its chunk is entity-ticking
/// (`EntityTickList` holds only `ENTITY_TICKING` chunks,
/// `PersistentEntitySectionManager`) — the state a
/// FULL-but-not-ticking chunk's entities live in.
#[test]
fn a_cart_outside_a_ticking_chunk_is_loaded_but_inert() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let pos = ChunkPos::new(0, 0);
    srv.server
        .overworld_mut()
        .world
        .entity_chunks
        .insert(pos, EntityChunkState::Loaded(vec![cart_payload(7)]));
    let payload = srv
        .server
        .overworld_mut()
        .world
        .take_entities(pos)
        .unwrap_or_default();
    srv.server
        .instantiate_entity_chunk(beichen_server::level::LevelId::OVERWORLD, pos, payload);
    let cart = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:chest_minecart")
        .map(|e| e.eid)
        .expect("cart");
    // Park it high above the platform and give it downward velocity: if it
    // ticked it would fall.
    srv.server.entity_of_mut(cart).expect("cart").pos =
        mc_data::math::Vec3::new(0.5, 260.0, 0.5);
    srv.server.entity_of_mut(cart).expect("cart").vel =
        mc_data::math::Vec3::new(0.0, -1.0, 0.0);
    let before = srv.server.entity_of(cart).expect("cart").pos;
    for _ in 0..20 {
        entities::tick(&mut srv.server);
    }
    let after = srv.server.entity_of(cart).expect("cart").pos;
    assert_eq!(
        (before.x, before.y, before.z),
        (after.x, after.y, after.z),
        "an entity outside the EntityTickList does not tick"
    );
    let _ = BlockPos::new(0, 0, 0);
    let _ = BOT;
}
