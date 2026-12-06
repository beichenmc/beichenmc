//! `BonemealableFeaturePlacerBlock`
//! (`BonemealableFeaturePlacerBlock`)
//! — the `BonemealableBlock` triple: `isValidBonemealTarget` =
//! air above, `isBonemealSuccess` = true, `performBonemeal` places the
//! block's configured feature at `pos.above()`: `moss_block` →
//! `moss_patch_bonemeal`, `pale_moss_block` → `pale_moss_patch_bonemeal`
//! (`Blocks`) — `vegetation_patch` features that convert
//! the `moss_replaceable`/`pale_moss_replaceable` neighbourhood to their
//! ground block (`VegetationPatchFeature`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "MossBot";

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

fn count_at_y(srv: &TestServer, y: i32, name: &str) -> i32 {
    let full = format!("minecraft:{name}");
    let mut n = 0;
    for x in -1..=7 {
        for z in -1..=5 {
            if name_at(srv, BlockPos::new(x, y, z)) == full {
                n += 1;
            }
        }
    }
    n
}

/// Three moss cells on a stone patch, one bone meal each.
fn meal_three(srv: &mut TestServer, c: &mut FakeClient, moss: &str) -> i32 {
    srv.cmd("fill -1 200 -1 7 200 5 minecraft:stone");
    srv.cmd("fill -1 201 -1 7 215 5 minecraft:air");
    for x in [1, 3, 5] {
        srv.cmd(&format!("setblock {x} 200 1 minecraft:{moss}"));
    }
    srv.tick_n(2);

    srv.give(N, "bone_meal", 8);
    c.hold(srv, "bone_meal");
    c.sync(srv, 2);
    for x in [1, 3, 5] {
        c.place(srv, BlockPos::new(x, 200, 1), 1);
        c.sync(srv, 4);
    }
    count_at_y(srv, 200, moss)
}

#[test]
fn moss_block_bonemeal_spreads_the_moss_patch() {
    // `BonemealableFeaturePlacerBlock.performBonemeal`
    // (`BonemealableFeaturePlacerBlock`) places
    // `moss_patch_bonemeal` (`vegetation_patch`, `xz_radius` 1-2, `depth`
    // 1) above the block: the `moss_replaceable` stone cells of the
    // disc become `moss_block`.
    let (mut srv, mut c) = boot();
    let moss = meal_three(&mut srv, &mut c, "moss_block");
    assert!(
        moss > 3,
        "the patch converted stone neighbours to moss ({moss} moss cells at the surface)"
    );
}

#[test]
fn pale_moss_block_bonemeal_spreads_the_pale_moss_patch() {
    // The pale twin (`Blocks` → `pale_moss_patch_bonemeal`).
    let (mut srv, mut c) = boot();
    let moss = meal_three(&mut srv, &mut c, "pale_moss_block");
    assert!(
        moss > 3,
        "the patch converted stone neighbours to pale moss ({moss} cells)"
    );
}
