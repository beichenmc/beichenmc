//! `Panda.aiStep` (`Panda`) counts a sneeze up one tick at a time; past 20 it ends
//! (`sneeze(false)`) and `afterSneeze` runs (`Panda`). Its gift,
//! `gameplay/panda_sneeze` (a slimeball in 1 of 700 rolls, `panda_sneeze.json`), spawns through
//! `spawnAtLocation` (`Panda`): at the panda's feet, in its own level, with no scatter.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "PandaSneeze";
/// `SNEEZE` (`Panda.sneeze` → `setFlag(2, …)`, `Panda`).
const FLAG_SNEEZE: u8 = 2;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn panda(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:panda")
        .map(|e| e.eid)
        .expect("a panda")
}

/// `(flags, sneeze counter)` of the panda.
fn sneeze_state(srv: &TestServer, eid: i32) -> (u8, i32) {
    match &srv.server.entity_of(eid).expect("panda").data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Panda { flags, sneeze_counter, .. } => (flags, sneeze_counter),
            _ => panic!("not a panda"),
        },
        _ => panic!("panda is not a mob"),
    }
}

/// Start a sneeze as the goal does (`Panda.sneeze(true)`), with the counter at `counter`.
fn start_sneeze(srv: &mut TestServer, eid: i32, counter: i32) {
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Panda { flags, sneeze_counter, .. } = &mut m.variant {
                *flags |= FLAG_SNEEZE;
                *sneeze_counter = counter;
            }
        }
    }
}

fn slimeballs(srv: &TestServer) -> Vec<i32> {
    srv.item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:slime_ball" => Some(eid),
            _ => None,
        })
        .collect()
}

#[test]
fn a_panda_sneeze_lasts_twenty_one_ticks_and_its_slimeball_lands_at_its_feet() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:panda 0.5 201 2.5 {NoAI:1b}");
    srv.tick_n(2);
    let eid = panda(&srv);
    c.sync(&mut srv, 2);

    // The counter rises one a tick; the sneeze is still on at 20 and ends on the 21st tick.
    start_sneeze(&mut srv, eid, 0);
    srv.tick_n(20);
    assert_eq!(sneeze_state(&srv, eid), (FLAG_SNEEZE, 20), "the sneeze runs to 20 ticks");
    srv.tick();
    assert_eq!(sneeze_state(&srv, eid), (0, 0), "the 21st tick ends the sneeze and resets the counter");

    // The gift is a slimeball in 1 of 700 sneezes: drive sneezes until one lands (each one is a
    // single tick from counter 20), so the drop comes from the real `afterSneeze` path.
    let mut sneezes = 0;
    while slimeballs(&srv).is_empty() {
        start_sneeze(&mut srv, eid, 20);
        srv.tick();
        sneezes += 1;
        assert!(sneezes < 20_000, "no slimeball after {sneezes} sneezes");
    }
    c.sync(&mut srv, 2);

    let item = slimeballs(&srv)[0];
    // `spawnAtLocation` (`Entity`): the feet, no scatter. The spawn packet is the
    // drop's position before the item moves.
    let add = c
        .all::<wp::AddEntity>()
        .into_iter()
        .find(|p| p.id == item)
        .expect("the client gets add_entity for the slimeball");
    assert!((add.x - 0.5).abs() < 1e-6, "the slimeball spawns at the panda's x, exactly: {}", add.x);
    assert!((add.z - 2.5).abs() < 1e-6, "the slimeball spawns at the panda's z, exactly: {}", add.z);
    assert!((add.y - 201.0).abs() <= 0.5, "the slimeball spawns at the panda's feet: {}", add.y);
}
