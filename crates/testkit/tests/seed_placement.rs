//! `BlockItem` placement for the custom-named items (`Items`:
//! `createBlockItemWithCustomItemName(block)`). `wheat_seeds`, `carrot`,
//! `potato`, the stem seeds, `cocoa_beans` and `nether_wart` are `BlockItem`s
//! over a block whose NAME differs from the item's, so a name-only item → block
//! lookup found nothing and the click silently dropped the seed.
//!
//! Vanilla anchors: `Items` (`WHEAT_SEEDS` →
//! `Blocks.WHEAT`), (pumpkin/melon stems),
//! (`BEETROOT_SEEDS`), `CropBlock` (`getBaseSeedId`),
//! `ItemNameBlockItem` placement through `BlockItem.getBlock`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "SeedBot";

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

fn age_at(srv: &TestServer, pos: BlockPos) -> Option<u32> {
    srv.server.overworld().world.block_state(pos).property("age").and_then(|a| a.parse().ok())
}

/// Every custom-named crop item plants its block on farmland.
#[test]
fn seeds_place_their_crop_block() {
    let (mut srv, mut c) = boot();
    // A 7-wide farmland row at y=200; the crops land at y=201. The row is hydrated (`moisture=7`): a dry farmland with
    // no crop above turns to dirt on a random tick (`FarmlandBlock.randomTick`, `FarmlandBlock`, see
    // `beichen-world` `soil_random_tick`), so a plain farmland decays into dirt during the test's ticks.
    for x in 0..7 {
        srv.cmd(&format!("setblock {x} 200 2 minecraft:farmland[moisture=7]"));
    }
    srv.tick_n(2);
    let cases = [
        ("wheat_seeds", "minecraft:wheat"),
        ("beetroot_seeds", "minecraft:beetroots"),
        ("carrot", "minecraft:carrots"),
        ("potato", "minecraft:potatoes"),
        ("pumpkin_seeds", "minecraft:pumpkin_stem"),
        ("melon_seeds", "minecraft:melon_stem"),
        ("torchflower_seeds", "minecraft:torchflower_crop"),
    ];
    for (i, (item, block)) in cases.iter().enumerate() {
        let x = i as i32;
        srv.give(N, item, 1);
        c.hold(&mut srv, item);
        c.sync(&mut srv, 2);
        let before = srv.count_item(N, item);
        assert_eq!(before, 1, "{item} must be in the inventory before the click");
        // Click the farmland's top face: the crop goes into the cell above.
        c.place(&mut srv, BlockPos::new(x, 200, 2), 1);
        c.sync(&mut srv, 4);
        assert_eq!(
            name_at(&srv, BlockPos::new(x, 201, 2)),
            *block,
            "{item} must plant {block}"
        );
        assert_eq!(srv.count_item(N, item), 0, "{item} is consumed by the plant");
    }
}

/// Wheat plants and then grows through bone meal to the mature age, which is
/// the survival loop's step 7 (`survival_run.js`).
#[test]
fn wheat_seeds_plant_and_mature_with_bone_meal() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 4 200 4 minecraft:farmland[moisture=7]");
    srv.tick_n(2);
    srv.give(N, "wheat_seeds", 1);
    c.hold(&mut srv, "wheat_seeds");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(4, 200, 4), 1);
    c.sync(&mut srv, 4);
    let crop = BlockPos::new(4, 201, 4);
    assert_eq!(name_at(&srv, crop), "minecraft:wheat");
    assert_eq!(age_at(&srv, crop), Some(0), "a fresh crop starts at age 0");
    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    // `CropBlock.getBonemealAgeIncrease` is 2..5, so 7 is the worst case.
    for _ in 0..8 {
        c.place(&mut srv, crop, 1);
        c.sync(&mut srv, 2);
        if age_at(&srv, crop) == Some(7) {
            break;
        }
    }
    assert_eq!(age_at(&srv, crop), Some(7), "bone meal matures wheat to age 7");
}
