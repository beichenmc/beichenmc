//! `HappyGhast.ageBoundaryReached` → `babyGhastSetup` (`HappyGhast`): an adult that becomes a baby clears its
//! still timeout through `setServerStillTimeout(0)`, which syncs the STAYS_STILL flag (synched index 19) to the clients.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "HappyGhastBabyT";

#[test]
fn a_ghast_that_turns_baby_clears_its_still_flag_on_the_clients() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:happy_ghast 3.5 205.0 0.5 {still_timeout:100,NoAI:1b}");
    srv.tick_n(2);
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:happy_ghast")
        .map(|e| e.eid)
        .expect("happy ghast");
    // An adult on a still timeout: the flag is set and was pushed when the timeout loaded.
    let stays_before = match &srv.server.entity_of(eid).expect("ghast").data {
        EntData::Mob(m) => matches!(m.variant, MobVariant::HappyGhast { stays_still: true, .. }),
        _ => false,
    };
    assert!(stays_before, "the adult starts on a still timeout");

    // Age it into a baby: the next tick reconciles the goals and the still timeout (ageBoundaryReached).
    c.clear_journal();
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("ghast").data {
        m.age = -24000;
    }
    srv.tick_n(2);
    c.sync(&mut srv, 4);

    let (timeout, stays) = match &srv.server.entity_of(eid).expect("ghast").data {
        EntData::Mob(m) => match m.variant {
            MobVariant::HappyGhast { still_timeout, stays_still, .. } => (still_timeout, stays_still),
            _ => panic!("not a happy ghast"),
        },
        _ => panic!("not a mob"),
    };
    assert_eq!(timeout, 0, "babyGhastSetup clears the still timeout (HappyGhast)");
    assert!(!stays, "the flag follows the cleared timeout");

    let pushed_clear = c.all::<wp::SetEntityData>().iter().any(|pkt| {
        pkt.id == eid
            && pkt.items.iter().any(|it| it.index == 19 && matches!(it.value, EntityDataValue::Boolean(false)))
    });
    assert!(pushed_clear, "the cleared STAYS_STILL flag (index 19 = false) reaches the clients");
}
