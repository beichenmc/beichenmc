//! A block placement's sound carries a fresh sound seed, not the tick count.
//!
//! Vanilla `Level.playSound` gives every sound packet `soundSeedGenerator.nextLong()` (`Level`),
//! so two sounds in one tick never share a seed. `play_place_sound` sent `server.tick_count`, which is a small number
//! and repeats for every placement in the same tick; it now draws `server.next_sound_seed()`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;
use std::collections::HashSet;

const PLACER: &str = "SeedPlace";
const WATCHER: &str = "SeedWatch";

/// The block-centre sound position `play_place_sound` encodes (`x * 8` as an `i32`, `Level.playSound`).
fn sound_xyz(pos: BlockPos) -> (i32, i32, i32) {
    (
        ((pos.x as f64 + 0.5) * 8.0) as i32,
        ((pos.y as f64 + 0.5) * 8.0) as i32,
        ((pos.z as f64 + 0.5) * 8.0) as i32,
    )
}

#[test]
fn each_placement_sound_has_its_own_seed_outside_the_tick_range() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut placer = FakeClient::connect(&mut srv, PLACER);
    srv.tp(PLACER, 0.5, 201.0, 0.5);
    srv.player_mut(PLACER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(PLACER, "stone", 3);
    placer.hold(&mut srv, "stone");
    let mut watcher = FakeClient::connect(&mut srv, WATCHER);
    srv.tp(WATCHER, 4.5, 201.0, 0.5);
    placer.sync(&mut srv, 4);
    watcher.sync(&mut srv, 4);

    // The three placements land on the platform (stone at y 200), all in one batch of packets.
    let spots = [BlockPos::new(3, 201, 3), BlockPos::new(3, 201, 5), BlockPos::new(5, 201, 3)];
    for spot in spots {
        placer.place(&mut srv, BlockPos::new(spot.x, 200, spot.z), 1);
    }
    watcher.sync(&mut srv, 4);

    let seeds: Vec<i64> = spots
        .iter()
        .map(|&spot| {
            let (x, y, z) = sound_xyz(spot);
            let sounds: Vec<i64> = watcher
                .all::<wp::Sound>()
                .into_iter()
                .filter(|s| (s.x, s.y, s.z) == (x, y, z))
                .map(|s| s.seed)
                .collect();
            assert_eq!(sounds.len(), 1, "one place sound reaches the watcher for the block at {spot:?}");
            sounds[0]
        })
        .collect();

    let distinct: HashSet<i64> = seeds.iter().copied().collect();
    assert_eq!(distinct.len(), seeds.len(), "placements in one tick get different sound seeds: {seeds:?}");
    for seed in &seeds {
        assert!(
            seed.unsigned_abs() > u32::MAX as u64,
            "the place sound's seed {seed} is a tick count, not a `soundSeedGenerator.nextLong()` draw (Level)"
        );
    }
}
