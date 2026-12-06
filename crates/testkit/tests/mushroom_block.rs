//! `MushroomBlock` (`MushroomBlock`) —
//! `randomTick`: the 1/25 same-kind spread (`nextInt(3)-1,
//! nextInt(2)-nextInt(2), nextInt(3)-1` walk, `setBlock(..., 2)`), the
//! `BonemealableBlock` triple (`isBonemealSuccess` =
//! `nextFloat() < 0.4`) and `growMushroom` — the
//! `huge_brown_mushroom`/`huge_red_mushroom` configured features
//! (`Blocks`) placing `mushroom_stem` + the cap blocks.
//! `canSurvive` needs raw brightness < 13 over a solid-render
//! block, so the tests run in a sealed dark room.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "ShroomBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A sealed stone room over a grass floor — interior light 0 and 9×9
    // free cells, wider than the biggest cap disc (`foliage_radius` 3).
    srv.cmd("fill 6 201 6 16 216 16 minecraft:stone");
    srv.cmd("fill 7 201 7 15 215 15 minecraft:air");
    srv.cmd("fill 7 200 7 15 200 15 minecraft:grass_block");
    // Let the fill's queued light work drain (`World::tick_light` →
    // `runLightUpdates`) so the interior reads its steady sky-0 light —
    // what a vanilla random tick observes — instead of a transient.
    srv.tick_n(25);
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 11.5, 201.0, 11.5);
    (srv, c)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

/// Mushrooms of any kind inside the room.
fn mushrooms(srv: &TestServer) -> i32 {
    let mut n = 0;
    for x in 7..=15 {
        for z in 7..=15 {
            for y in 201..=215 {
                if matches!(
                    name_at(srv, BlockPos::new(x, y, z)),
                    "minecraft:brown_mushroom" | "minecraft:red_mushroom"
                ) {
                    n += 1;
                }
            }
        }
    }
    n
}

/// Blocks of any kind inside the room (the room starts all-air).
fn placed(srv: &TestServer, names: &[&str]) -> bool {
    (7..=15).any(|x| {
        (7..=15).any(|z| (201..=215).any(|y| names.contains(&name_at(srv, BlockPos::new(x, y, z)))))
    })
}

#[test]
fn mushroom_bonemeal_grows_a_giant_mushroom() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 11 201 11 minecraft:brown_mushroom");
    srv.tick_n(2);
    assert_eq!(mushrooms(&srv), 1, "the mushroom sits in the dark room");

    srv.give(N, "bone_meal", 16);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);

    // `MushroomBlock.performBonemeal` (`MushroomBlock`) →
    // `growMushroom` on the `nextFloat() < 0.4` success roll —
    // grow within 40 clicks (the 0.6 tail is 1e-9 there).
    let pos = BlockPos::new(11, 201, 11);
    let mut clicks = 0;
    while mushrooms(&srv) == 1 && clicks < 40 {
        c.place(&mut srv, pos, 1);
        c.sync(&mut srv, 4);
        clicks += 1;
    }
    assert_eq!(
        name_at(&srv, pos),
        "minecraft:mushroom_stem",
        "the giant mushroom stem replaced the mushroom ({clicks} clicks)"
    );
    assert!(
        placed(&srv, &["minecraft:brown_mushroom_block"]),
        "the brown cap grew around the stem"
    );
}

#[test]
fn mushroom_random_tick_spreads_in_the_dark() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 11 201 11 minecraft:brown_mushroom");
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // `MushroomBlock.randomTick` (`MushroomBlock`) — the 1/25
    // spread; the walk can only settle on dark cells with solid ground.
    for _ in 0..2000 {
        let state = srv.server.overworld().world.block_state(BlockPos::new(11, 201, 11));
        let level = srv.server.overworld().id;
        beichen_world::behavior::random_tick(
            &mut srv.server.level_ctx(level),
            BlockPos::new(11, 201, 11),
            state,
        );
    }
    assert!(
        mushrooms(&srv) >= 2,
        "the mushroom spread to another dark cell ({} mushrooms)",
        mushrooms(&srv)
    );
}
