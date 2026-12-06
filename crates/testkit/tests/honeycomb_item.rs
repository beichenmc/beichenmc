//! `HoneycombItem` (`HoneycombItem`) — `useOn` waxes the
//! `WAXABLES` copper blocks in place (`getWaxed`),
//! consuming one honeycomb ( — the unconditional `shrink`), and
//! `tryApplyToSign` waxes a sign even a blank one
//! (`canApplyToSign` overrides the `hasMessage` gate).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "WaxBot";
const SIGN: BlockPos = BlockPos::new(2, 201, 0);
const COPPER: BlockPos = BlockPos::new(2, 200, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 2.5, 201.0, -2.5);
    (srv, c)
}

/// Waxing swaps the clicked copper block for its same-stage waxed twin and
/// consumes one honeycomb; a non-WAXABLES block PASSes untouched.
#[test]
fn honeycomb_waxes_the_clicked_copper_block_in_place() {
    let (mut srv, mut c) = boot();
    // Platform top cell swapped for an unwaxed copper block.
    srv.cmd("setblock 2 200 0 minecraft:copper_block");
    srv.tick_n(2);
    assert_eq!(srv.block_name(COPPER), "minecraft:copper_block");

    srv.give(N, "honeycomb", 8);
    c.hold(&mut srv, "honeycomb");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "honeycomb");

    c.place(&mut srv, COPPER, 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.block_name(COPPER), "minecraft:waxed_copper_block", "waxed in place");
    assert_eq!(srv.count_item(N, "honeycomb"), before - 1, "one honeycomb consumed");

    // Stone is not a WAXABLES entry — `HoneycombItem.getWaxed` empty is
    // `InteractionResult.PASS`: no change, no consume (`HoneycombItem`).
    let stone = BlockPos::new(3, 200, 0);
    c.place(&mut srv, stone, 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.block_name(stone), "minecraft:stone", "PASS leaves the block");
    assert_eq!(srv.count_item(N, "honeycomb"), before - 1, "PASS consumes nothing");
}

/// `tryApplyToSign` waxes the sign (blank included) once; the
/// `!sign.isWaxed()` gate (`SignBlock`) swallows later uses.
#[test]
fn honeycomb_waxes_a_blank_sign_once() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:oak_sign");
    srv.tick_n(2);

    srv.give(N, "honeycomb", 8);
    c.hold(&mut srv, "honeycomb");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "honeycomb");

    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    let level = srv.server.overworld().id;
    let be = srv.server.level(level).world.block_entity(SIGN).cloned().expect("sign BE");
    assert_eq!(be.get_byte("is_waxed"), Some(1), "blank sign takes the wax");
    assert_eq!(srv.count_item(N, "honeycomb"), before - 1, "one honeycomb consumed");

    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item(N, "honeycomb"), before - 1, "waxed sign consumes nothing");
}
