//! `NetherFungusBlock`
//! (`NetherFungusBlock`) — the
//! `BonemealableBlock` triple: `isValidBonemealTarget` needs
//! the `grows_on` nylium below (`Blocks`) and
//! `pos.above()` inside build height, `isBonemealSuccess` =
//! `nextFloat() < 0.4`, `performBonemeal` places the block's huge-fungus
//! configured feature (`crimson_fungus_planted`/`warped_fungus_planted`)
//! at `pos` — a `crimson_stem`/`warped_stem` trunk with the
//! `nether_wart_block`/`warped_wart_block` hat.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "FungusBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Headroom for the huge fungus (`HugeFungusFeature` heights 4..26).
    srv.cmd("fill -15 201 -15 15 240 15 minecraft:air");
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

/// Any cell of `names` in the column box around `pos`.
fn any_near(srv: &TestServer, pos: BlockPos, names: &[&str]) -> bool {
    (0..=30).any(|y| {
        (-2..=2).any(|x| {
            (-2..=2).any(|z| names.contains(&name_at(srv, BlockPos::new(pos.x + x, pos.y + y, pos.z + z))))
        })
    })
}

#[test]
fn crimson_fungus_bonemeal_grows_a_huge_fungus() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 1 200 -1 5 200 3 minecraft:crimson_nylium");
    srv.cmd("setblock 3 201 1 minecraft:crimson_fungus");
    srv.tick_n(2);

    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");

    // `NetherFungusBlock.performBonemeal` (`NetherFungusBlock`)
    // on the `nextFloat() < 0.4` success roll — grow within 20 clicks.
    let pos = BlockPos::new(3, 201, 1);
    let mut clicks = 0;
    while name_at(&srv, pos) == "minecraft:crimson_fungus" && clicks < 20 {
        c.place(&mut srv, pos, 1);
        c.sync(&mut srv, 4);
        clicks += 1;
    }
    assert_eq!(
        name_at(&srv, pos),
        "minecraft:crimson_stem",
        "the huge fungus trunk replaced the fungus ({clicks} clicks)"
    );
    assert!(srv.count_item(N, "bone_meal") < before, "meals were consumed");
    assert!(
        any_near(&srv, pos, &["minecraft:nether_wart_block", "minecraft:shroomlight"]),
        "the fungus hat/decor grew above the stem"
    );
}

#[test]
fn warped_fungus_bonemeal_grows_a_huge_fungus() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 1 200 -1 5 200 3 minecraft:warped_nylium");
    srv.cmd("setblock 3 201 1 minecraft:warped_fungus");
    srv.tick_n(2);

    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);

    let pos = BlockPos::new(3, 201, 1);
    let mut clicks = 0;
    while name_at(&srv, pos) == "minecraft:warped_fungus" && clicks < 20 {
        c.place(&mut srv, pos, 1);
        c.sync(&mut srv, 4);
        clicks += 1;
    }
    assert_eq!(
        name_at(&srv, pos),
        "minecraft:warped_stem",
        "the huge fungus trunk replaced the fungus ({clicks} clicks)"
    );
    assert!(
        any_near(&srv, pos, &["minecraft:warped_wart_block", "minecraft:shroomlight"]),
        "the fungus hat/decor grew above the stem"
    );
}
