//! `AzaleaBlock` (`AzaleaBlock`) — `mayPlaceOn` is the
//! `supports_azalea` tag (not the generic vegetation support the
//! `BelowSturdy` kind approximates), for both `minecraft:azalea` and
//! `minecraft:flowering_azalea` (one Java class); losing the support pops
//! the plant (`VegetationBlock.updateShape`). The bonemeal triple
//! (`AzaleaBlock`, `TreeGrower.AZALEA` — the `azalea_tree`
//! configured feature) runs through the live `FeatureLevel` bridge
//! (`gameplay::live_features`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "AzaBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

#[test]
fn azalea_needs_the_supports_azalea_tag_below() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 200 0 minecraft:grass_block");
    srv.cmd("setblock 4 200 0 minecraft:stone");
    srv.cmd("setblock 6 200 0 minecraft:stone");
    srv.tick_n(2);

    srv.give(N, "azalea", 8);
    srv.give(N, "flowering_azalea", 8);
    c.hold(&mut srv, "azalea");
    c.sync(&mut srv, 2);

    // Grass block (in `supports_azalea`): placement succeeds and consumes
    // one (`BlockItem.place` → `can_survive_state`).
    c.place(&mut srv, BlockPos::new(2, 200, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, BlockPos::new(2, 201, 0)), "minecraft:azalea", "azalea sits on supports_azalea");
    assert_eq!(srv.count_item(N, "azalea"), 7, "placement consumes one");

    // Stone (not in `supports_azalea`): placement is refused, item kept.
    c.place(&mut srv, BlockPos::new(4, 200, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, BlockPos::new(4, 201, 0)), "minecraft:air", "azalea refuses stone");
    assert_eq!(srv.count_item(N, "azalea"), 7, "refused placement consumes nothing");

    // `flowering_azalea` written on stone by `/setblock` (vanilla does not
    // run `canSurvive` there) survives until a neighbour update runs
    // `updateShape` — then the support check pops it.
    srv.cmd("setblock 6 201 0 minecraft:flowering_azalea");
    srv.tick_n(2);
    assert_eq!(name_at(&srv, BlockPos::new(6, 201, 0)), "minecraft:flowering_azalea", "/setblock bypasses canSurvive");
    srv.cmd("setblock 7 201 0 minecraft:stone");
    srv.tick_n(2);
    assert_eq!(name_at(&srv, BlockPos::new(6, 201, 0)), "minecraft:air", "unsupported flowering azalea pops");

    // The supported azalea survives the same neighbour-update sweep.
    srv.cmd("setblock 3 201 0 minecraft:stone");
    srv.tick_n(2);
    assert_eq!(name_at(&srv, BlockPos::new(2, 201, 0)), "minecraft:azalea", "supported azalea stays");
}

#[test]
fn azalea_bonemeal_grows_the_azalea_tree() {
    // `AzaleaBlock.performBonemeal` (`AzaleaBlock`) →
    // `TreeGrower.AZALEA.growTree` places `azalea_tree` (`TreeGrower`):
    // an oak-log trunk with `rooted_dirt` below it and azalea leaves above.
    let (mut srv, mut c) = boot();
    srv.cmd("fill -15 201 -15 15 240 15 minecraft:air");
    srv.cmd("setblock 2 200 0 minecraft:grass_block");
    srv.cmd("setblock 2 201 0 minecraft:azalea");
    srv.tick_n(2);

    srv.give(N, "bone_meal", 32);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);

    // `isBonemealSuccess` (`AzaleaBlock`) rolls
    // `nextFloat() < 0.45` per click — grow within 30.
    let pos = BlockPos::new(2, 201, 0);
    let mut clicks = 0;
    while name_at(&srv, pos) == "minecraft:azalea" && clicks < 30 {
        c.place(&mut srv, pos, 1);
        c.sync(&mut srv, 4);
        clicks += 1;
    }
    assert_eq!(
        name_at(&srv, pos),
        "minecraft:oak_log",
        "the azalea tree trunk lands on the plant cell ({clicks} clicks)"
    );
    assert_eq!(
        name_at(&srv, BlockPos::new(2, 200, 0)),
        "minecraft:rooted_dirt",
        "the azalea tree roots below the trunk"
    );
    let leaves = (202..=225).any(|y| {
        (-5..=5).any(|x| {
            (-5..=5).any(|z| {
                matches!(
                    name_at(&srv, BlockPos::new(2 + x, y, z)),
                    "minecraft:azalea_leaves" | "minecraft:flowering_azalea_leaves"
                )
            })
        })
    });
    assert!(leaves, "the azalea canopy grew");
}
