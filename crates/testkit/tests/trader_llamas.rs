//! Wandering-trader llamas (`WanderingTraderSpawner.spawn` →
//! `tryToSpawnLlamaFor(level, trader, 4)` twice).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

fn count(srv: &TestServer, kind: &str) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == kind))
        .count()
}

#[test]
fn wandering_trader_spawns_with_two_llamas() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // The spoiler path: `spawn_trader` is what the spawner calls once its
    // 24000-tick delay and the spawn-chance roll pass (the spawner path is
    // covered by `wandering_trader::tick`'s own slice; the radius-48 search
    // needs more terrain than the 31x31 test platform).
    let trader = beichen_server::gameplay::wandering_trader::spawn_trader(
        &mut srv.server,
        beichen_world::LevelId::OVERWORLD,
        mc_data::math::BlockPos::new(0, 201, 3),
    )
    .expect("trader spawned");
    srv.tick_n(4);
    assert_eq!(count(&srv, "minecraft:wandering_trader"), 1, "one trader");
    assert_eq!(
        count(&srv, "minecraft:trader_llama"),
        2,
        "the spawn brings two trader llamas"
    );

    // Both must be leashed to the trader (`llama.setLeashedTo(trader, true)`).
    let leashed = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| {
            matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:trader_llama")
        })
        .filter(|e| {
            beichen_server::gameplay::leash::leash_of(e)
                .and_then(|d| d.holder)
                .map(|h| h == beichen_server::entity::leash::LeashHolder::Entity(trader))
                .unwrap_or(false)
        })
        .count();
    assert_eq!(leashed, 2, "both llamas are leashed to the trader");
}
