//! `FishingRodItem` (`FishingRodItem`) — `use` alternates on
//! `player.fishing`: a second use retrieves ( — `retrieve` +
//! `hurtAndBreak` + the bobber and `Player.fishing` go away,
//! `FishingHook`) while a use with no line out casts a new
//! `FishingHook`. The bobber tick, bite timing and loot roll
//! live in `crates/testkit/tests/fishing.rs`.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "RodBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// The bobber the rod will act on: `Player.fishing` (`FishingHook`)
/// — the entity `retrieve` reads.
fn bobber(srv: &TestServer) -> Option<i32> {
    let eid = srv
        .server
        .players.players
        .values()
        .find(|p| p.identity.name == N)
        .and_then(|p| p.fishing)?;
    matches!(
        srv.server.entity_of(eid).map(|e| &e.data),
        Some(EntData::FishingBobber { .. })
    )
    .then_some(eid)
}

/// Cast → retrieve → cast again: the `player.fishing != null` switch in
/// `FishingRodItem.use` (`FishingRodItem`).
#[test]
fn rod_use_casts_then_reels_and_casts_again() {
    let (mut srv, mut c) = boot();
    // Stone basin with open water, pillar in the middle, look into the
    // pool (same fixture as `fishing.rs`).
    srv.cmd("fill 0 201 0 12 204 12 minecraft:stone");
    srv.cmd("fill 1 201 1 11 204 11 minecraft:water");
    srv.cmd("setblock 6 204 6 minecraft:stone");
    srv.tp(N, 6.5, 205.0, 6.5);
    srv.tick_n(2);
    srv.give(N, "fishing_rod", 1);
    c.hold(&mut srv, "fishing_rod");
    c.sync(&mut srv, 2);
    c.look_at(&mut srv, Vec3::new(6.5, 202.0, 12.0));

    // Cast: `player.fishing == null` → `new FishingHook(player, level,
    // luck, lureSpeed)` (`FishingRodItem`).
    c.use_item(&mut srv, 0);
    srv.tick_n(1);
    let hook = bobber(&srv).expect("bobber spawned by the cast");

    // Retrieve: `player.fishing.retrieve(...)` removes the
    // hook and clears the owner link (`FishingHook`).
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    assert!(
        srv.server.entity_of(hook).map(|e| e.removed).unwrap_or(true),
        "reel removes the bobber"
    );
    assert_eq!(bobber(&srv), None, "Player.fishing cleared");

    // With no line out the next use casts again.
    c.use_item(&mut srv, 0);
    srv.tick_n(1);
    assert!(bobber(&srv).is_some(), "the third use casts a new bobber");
}
