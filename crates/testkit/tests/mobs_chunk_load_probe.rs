//! Probe: animals loaded from the world's `entities/` region files.
//!
//! Bug report (S1 playtest): sheep/cows in the arena are 'braindead' (no AI
//! movement) and drop NOTHING except XP when killed.
//!
//! Hypotheses under test:
//! 1. `chunk_loaded_mob_has_goals` — a mob decoded from a stored entity chunk
//!    must get its `registerGoals` set like `EntityType.create` does
//!    (`LevelEntityGetter` insertion runs the type constructor in vanilla).
//! 2. `chunk_loaded_cow_drops_beef_and_leather` — killing it drops loot.

use beichen_player::entity::nbt::{entity_from_nbt, EntityLoad};
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;
use mc_nbt::{Compound, List, Tag};

const N: &str = "ChunkL";

fn cow_nbt() -> Compound {
    let mut c = Compound::new();
    c.put_str("id", "minecraft:cow");
    c.insert(
        "Pos",
        Tag::List(List::from_vec(vec![
            Tag::Double(3.5),
            Tag::Double(201.0),
            Tag::Double(0.5),
        ])),
    );
    c.insert(
        "Motion",
        Tag::List(List::from_vec(vec![
            Tag::Double(0.0),
            Tag::Double(0.0),
            Tag::Double(0.0),
        ])),
    );
    c.insert(
        "Rotation",
        Tag::List(List::from_vec(vec![Tag::Float(0.0), Tag::Float(0.0)])),
    );
    c.put_float("Health", 10.0);
    c.put_short("HurtTime", 0);
    c.put_int("HurtByTimestamp", 0);
    c.put_short("DeathTime", 0);
    c.put_float("AbsorptionAmount", 0.0);
    c.put_bool("OnGround", true);
    c.put_bool("Invulnerable", false);
    c.put_int("PortalCooldown", 0);
    c.put_short("Fire", 0);
    c.put_int("Age", 0);
    c.put_bool("CanPickUpLoot", false);
    c.put_bool("PersistenceRequired", true);
    c.put_bool("LeftHanded", false);
    // `UUID` as IntArray (vanilla Entity.saveWithoutId writes ints).
    c.insert("UUID", Tag::IntArray(vec![11, 22, 33, 44]));
    let attr = |id: &str, base: f64| {
        let mut a = Compound::new();
        a.put_str("id", id);
        a.put_double("base", base);
        Tag::Compound(a)
    };
    c.insert(
        "attributes",
        Tag::List(List::from_vec(vec![
            attr("minecraft:max_health", 10.0),
            attr("minecraft:movement_speed", 0.2),
            attr("minecraft:attack_damage", 1.0),
            attr("minecraft:follow_range", 16.0),
        ])),
    );
    c
}

#[test]
fn probe_chunk_loaded_mob_state() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();

    // Insert the cow through the persistence chunk path — the same one the
    // play server uses on chunk load.
    let tag = cow_nbt();
    let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else {
        panic!("cow decodes live");
    };
    let chunk = ChunkPos::new(0, 12);
    let mut entities = Compound::new();
    entities.put_int("DataVersion", 4325);
    entities.insert(
        "Position",
        Tag::IntArray(vec![chunk.x, chunk.z]),
    );
    entities.insert(
        "Entities",
        Tag::List(List::from_vec(vec![Tag::Compound(tag.clone())])),
    );
    // `instantiate_entity_chunk` consumes the decoded payload.
    {
        let added = srv.server.instantiate_entity_chunk(
            beichen_server::level::LevelId::OVERWORLD,
            chunk,
            vec![tag.clone()],
        );
        eprintln!("instantiate added {added} entities (loaded={})", loaded.uuid);
    }

    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:cow"))
        .map(|e| e.eid);
    let Some(eid) = eid else {
        panic!("cow not inserted from the chunk payload");
    };

    let (goal_count, target_count, no_ai) = srv
        .server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(m) => (m.ai.goals.available.len(), m.ai.targets.available.len(), m.no_ai),
            _ => unreachable!(),
        })
        .unwrap();
    eprintln!("PROBE chunk-loaded cow: goals={goal_count} targets={target_count} no_ai={no_ai}");
    assert!(goal_count > 0, "chunk-loaded cow registered NO goals (braindead)");

    // Now kill it and inspect drops.
    let before: Vec<i32> = srv.item_entities().iter().map(|(e, _)| *e).collect();
    let player = FakeClient::connect(&mut srv, N);
    // Stand clear of the cow: its loot now spawns at its feet (`Entity.spawnAtLocation`), and a
    // player on that spot picks the stacks up once the 10-tick pickup delay ends.
    srv.tp(N, 10.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    let out = srv.cmd(&format!("damage {} 20 minecraft:generic", "@e[type=minecraft:cow,limit=1]"));
    eprintln!("damage cmd: {out}");
    srv.tick_n(40);
    let _ = player;
    let new_items: Vec<String> = srv
        .item_entities()
        .iter()
        .filter(|(e, _)| !before.contains(e))
        .filter_map(|(e, _)| srv.server.entity_of(*e))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect();
    eprintln!("PROBE cow drops after kill: {new_items:?}");
    assert!(
        new_items.iter().any(|n| n == "minecraft:beef" || n == "minecraft:leather"),
        "cow dropped no beef/leather: {new_items:?}"
    );
}
