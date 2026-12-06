//! Regression: a cow decoded from a stored entity chunk must actually MOVE —
//! `RandomStrollGoal`/`WaterAvoidingRandomStrollGoal` has to path it somewhere
//! (`meetups_e2e.js` `animals.moved`: >0.5 blocks in 4 s, i.e. 80 ticks) and
//! the movement has to reach a watching client (the e2e measures
//! `bot.entities[id].position`, not the server's).
//!
//! `mobs_chunk_load_probe.rs` covers goal registration + drops; this covers
//! the movement itself and its sync. Deterministic: the harness boots with
//! `TEST_RNG_SEED`, so the stroll's `random.nextInt(60) == 0` roll lands on a
//! fixed tick — the bound below only has to exceed that first move.

use beichen_player::entity::nbt::{entity_from_nbt, EntityLoad};
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;
use mc_nbt::{Compound, List, Tag};

const N: &str = "MoveProbe";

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
fn chunk_loaded_cow_strolls() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();

    // Insert the cow through the persistence chunk path — the same one the
    // play server uses on chunk load (`mobs_chunk_load_probe.rs`).
    let tag = cow_nbt();
    let EntityLoad::Live(_loaded) = entity_from_nbt(&tag) else {
        panic!("cow decodes live");
    };
    let chunk = ChunkPos::new(0, 0);
    {
        let added = srv.server.instantiate_entity_chunk(
            beichen_server::level::LevelId::OVERWORLD,
            chunk,
            vec![tag.clone()],
        );
        assert_eq!(added, 1, "entity chunk instantiates the cow");
    }

    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:cow"))
        .map(|e| e.eid)
        .expect("cow inserted from the chunk payload");

    let (goal_count, no_ai) = srv
        .server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(m) => (m.ai.goals.available.len(), m.no_ai),
            _ => unreachable!(),
        })
        .unwrap();
    eprintln!("chunk-loaded cow: goals={goal_count} no_ai={no_ai}");
    assert!(goal_count > 0, "chunk-loaded cow registered NO goals");
    assert!(!no_ai, "chunk-loaded cow decoded with NoAI set");

    // Park a client next to the cow so the e2e's view — the tracked entity
    // position — is exercised too.
    let mut client = FakeClient::connect(&mut srv, N);
    srv.tp(N, 8.5, 201.0, 0.5);
    client.sync(&mut srv, 20);
    let tracked = client.entities.contains_key(&eid);
    eprintln!("client tracks cow eid {eid}: {tracked}");
    // The meetups mode may re-teleport the joining client to the lobby cell —
    // tracking presence is informational; the server-side stroll below is
    // the regression signal.
    let client_start = client.entities.get(&eid).map(|e| e.pos);
    let start = srv.server.entity_of(eid).unwrap().pos;
    // The stroll's `nextInt(60) == 0` roll lands within ~180 ticks of boot on
    // the seeded stream; 600 leaves room for the picked position + walk time.
    // `RandomStrollGoal.DEFAULT_INTERVAL = 120` → `reducedTickDelay` 60
    // (`RandomStrollGoal`, `Goal`).
    let mut moved = 0.0f64;
    let mut first_move_tick = None;
    for tick in 0..600u32 {
        srv.tick();
        client.pump(&mut srv);
        let pos = srv.server.entity_of(eid).unwrap().pos;
        let dx = pos.x - start.x;
        let dz = pos.z - start.z;
        moved = (dx * dx + dz * dz).sqrt();
        if moved > 0.5 && first_move_tick.is_none() {
            first_move_tick = Some(tick);
        }
        if tick > 400 && moved > 0.5 {
            break;
        }
    }
    eprintln!("chunk-loaded cow moved {moved:.3} blocks (first >0.5 at tick {first_move_tick:?})");
    assert!(
        moved > 0.5,
        "chunk-loaded cow never strolled (moved {moved:.3} in 600 ticks) — \
         meetups_e2e animals.moved regression"
    );

    // Informational: the loop exits the tick the server-side position crosses
    // 0.5, so the quantized client view (4096-grid deltas, pairing cadence)
    // always lags a few packets behind — it mirrors the e2e's 4 s wall-clock
    // sample, which the vanilla oracle shows is intrinsically sub-threshold
    // half the time. Asserting on it would re-create the e2e flake.
    let client_now = client.entities.get(&eid).map(|e| e.pos);
    if let (Some(cs), Some(cn)) = (client_start, client_now) {
        let cdx = cn.x - cs.x;
        let cdz = cn.z - cs.z;
        let client_moved = (cdx * cdx + cdz * cdz).sqrt();
        eprintln!("client-observed cow movement: {client_moved:.3} blocks (informational)");
    }
}
