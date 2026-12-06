//! A jukebox's comparator output is its record's `comparator_output` (`JukeboxBlock`,
//! `JukeboxBlockEntity.getComparatorOutput`), and a record change re-runs the comparators that read it
//! (`JukeboxBlockEntity.setChanged` → `BlockEntity.setChanged`, `BlockEntity`).
//!
//! Layout: a jukebox at `(4,201,5)`, a comparator at `(5,201,5)` facing west (it reads the jukebox).
//! (The record's removal path is covered by the jukebox tests.) `music_disc_13` has `comparator_output` 1 (`data/minecraft/jukebox_song/13.json`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "JukeboxReader";
const COMPARATOR: BlockPos = BlockPos::new(5, 201, 5);
const JUKEBOX: BlockPos = BlockPos::new(4, 201, 5);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -4.5, 201.0, 4.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("setblock 4 201 5 minecraft:jukebox[has_record=false]");
    srv.cmd("setblock 5 201 5 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.tick_n(2);
    (srv, c)
}

fn output(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .world
        .block_entity(COMPARATOR)
        .and_then(|t| t.get_int("OutputSignal"))
        .unwrap_or(0)
}

#[test]
fn a_record_in_the_jukebox_drives_the_comparator() {
    let (mut srv, mut c) = boot();
    srv.tick_n(2);
    assert_eq!(output(&srv), 0, "an empty jukebox reads 0");

    srv.give(N, "music_disc_13", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "music_disc_13");
    c.sync(&mut srv, 4);
    c.place(&mut srv, JUKEBOX, 1);
    srv.tick_n(4);
    assert_eq!(srv.block_name(JUKEBOX), "minecraft:jukebox", "the jukebox is still there");
    assert_eq!(output(&srv), 1, "the record's comparator_output is 1 (13.json)");

}
