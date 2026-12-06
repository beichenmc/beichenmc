//! `SpongeBlock` (`minecraft:sponge`) — water absorption
//! (`SpongeBlock`):
//! - `onPlace` (only when the block changed) and
//!   `neighborChanged` run `tryAbsorbWater`.
//! - `removeWaterBreadthFirstSearch` is
//!   `BlockPos.breadthFirstTraversal` (`BlockPos`): BFS from
//!   the sponge, `MAX_DEPTH` 6, `MAX_COUNT` 65 accepted nodes, spreading
//!   only through accepted cells. Water sources/flows clear (flags 11/3),
//!   waterlogged blocks un-waterlog (`SimpleWaterloggedBlock.pickupBlock`,
//!   `SimpleWaterloggedBlock`), the water plants drop and clear
//!   .
//! - More than one accepted node (the start always is) turns the sponge
//!   into `wet_sponge` (flag 2) and plays `block.sponge.absorb`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "SpongeBot";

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

fn put(srv: &mut TestServer, pos: BlockPos, block: &str) {
    let out = srv.cmd(&format!("setblock {} {} {} {block}", pos.x, pos.y, pos.z));
    assert!(!out.contains("Failed"), "setblock {block} at {pos:?}: {out}");
}

#[test]
fn absorbs_the_pool_and_turns_wet() {
    let (mut srv, _c) = boot();
    // A 2×2 source pool at y 201 (z 2..3, x 2..3); the sponge at (2,201,4)
    // touches it. No ticks between placements: the water cannot spread
    // before the absorb runs synchronously on sponge placement.
    for x in 2..=3 {
        for z in 2..=3 {
            put(&mut srv, BlockPos::new(x, 201, z), "minecraft:water");
        }
    }
    put(&mut srv, BlockPos::new(2, 201, 4), "minecraft:sponge");

    assert_eq!(
        name_at(&srv, BlockPos::new(2, 201, 4)),
        "minecraft:wet_sponge",
        "`tryAbsorbWater` writes the wet sponge (flag 2, `SpongeBlock`)"
    );
    for x in 2..=3 {
        for z in 2..=3 {
            assert_eq!(
                name_at(&srv, BlockPos::new(x, 201, z)),
                "minecraft:air",
                "pool cell ({x},201,{z}) drained"
            );
        }
    }
}

#[test]
fn dry_sponge_stays_dry() {
    let (mut srv, _c) = boot();
    put(&mut srv, BlockPos::new(6, 201, 6), "minecraft:sponge");
    // One accepted node (the start) — `> 1` is false.
    assert_eq!(name_at(&srv, BlockPos::new(6, 201, 6)), "minecraft:sponge");
}

#[test]
fn absorption_stops_at_depth_six() {
    let (mut srv, _c) = boot();
    // A straight 10-source line at y 201, z 8; the sponge at its west end
    // reaches exactly 6 cells (`MAX_DEPTH`, `SpongeBlock`): the
    // depth-6 cell is accepted but does not enqueue its neighbours
    // (`BlockPos`).
    for x in 1..=10 {
        put(&mut srv, BlockPos::new(x, 201, 8), "minecraft:water");
    }
    put(&mut srv, BlockPos::new(0, 201, 8), "minecraft:sponge");

    for x in 1..=6 {
        assert_eq!(
            name_at(&srv, BlockPos::new(x, 201, 8)),
            "minecraft:air",
            "water at depth {x} absorbed"
        );
    }
    assert_eq!(
        name_at(&srv, BlockPos::new(7, 201, 8)),
        "minecraft:water",
        "depth 7 is out of range"
    );
    assert_eq!(name_at(&srv, BlockPos::new(0, 201, 8)), "minecraft:wet_sponge");
}

#[test]
fn pool_absorption_caps_each_traversal_at_sixty_five() {
    let (mut srv, _c) = boot();
    // An 11³ source pool with the sponge dropped inside it (placement
    // replaces a water cell; the same-block gate still passes). A traversal
    // stops at 65 accepted nodes, the start included (`BlockPos`),
    // so it removes at most 64 water cells (`SpongeBlock`).
    // The first removal (`setBlockAndUpdate`, `SpongeBlock`) notifies
    // the sponge through `CollectingNeighborUpdater` (`Level`,
    // `CollectingNeighborUpdater`). The sponge is still dry, so its
    // `neighborChanged` (`SpongeBlock`) starts a nested traversal
    // inside that removal: 64 cells. Notifications from those removals queue
    // behind the running update. The outer traversal then resumes
    // over cells still reachable through water (`SKIP` cells are not expanded,
    // `BlockPos`) and takes 53 more: 64 + 53 = 117 removed.
    // Fixed BFS/neighbour order, no RNG: the total is deterministic.
    let out = srv.cmd("fill 1 201 1 11 211 11 minecraft:water");
    assert!(!out.contains("Failed"), "fill water: {out}");
    put(&mut srv, BlockPos::new(6, 206, 6), "minecraft:sponge");

    let mut left = 0;
    for x in 1..=11 {
        for y in 201..=211 {
            for z in 1..=11 {
                if name_at(&srv, BlockPos::new(x, y, z)) == "minecraft:water" {
                    left += 1;
                }
            }
        }
    }
    assert_eq!(left, 1213, "1330 sources minus the 117 cascaded absorptions");
    assert_eq!(name_at(&srv, BlockPos::new(6, 206, 6)), "minecraft:wet_sponge");
}
