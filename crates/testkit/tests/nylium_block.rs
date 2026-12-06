//! `NyliumBlock` (`NyliumBlock`) —
//! `performBonemeal`: one `NYLIUM_BONEMEAL` overlay at the cell
//! above (`NetherFeatures`); the crimson or warped vegetation
//! is picked by the nylium below. `randomTick` decays the block
//! to netherrack when `canBeNylium` fails — the cell above
//! dampens all light into the top face.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "NyliumBot";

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

/// Any grown vegetation at y 201 over the 5×5 nylium patch.
fn grown_over(srv: &TestServer) -> bool {
    (-1..=7).any(|x| (-1..=5).any(|z| name_at(srv, BlockPos::new(x, 201, z)) != "minecraft:air"))
}

/// One bone-meal click on `(3, 200, 1)` of a fresh 5×5 `nylium` patch.
fn meal_nylium(srv: &mut TestServer, c: &mut FakeClient, nylium: &str) {
    srv.cmd("fill -1 200 -1 7 200 5 minecraft:air");
    srv.cmd("fill -1 201 -1 7 215 5 minecraft:air");
    srv.cmd(&format!("fill -1 200 -1 7 200 5 minecraft:{nylium}"));
    srv.tick_n(2);

    srv.give(N, "bone_meal", 4);
    c.hold(srv, "bone_meal");
    c.sync(srv, 2);
    c.place(srv, BlockPos::new(3, 200, 1), 1);
    c.sync(srv, 4);
}

#[test]
fn crimson_nylium_bonemeal_plants_crimson_vegetation() {
    // `NyliumBlock.performBonemeal` (`NyliumBlock`) — the
    // `NYLIUM_BONEMEAL` overlay places `crimson_roots` / `crimson_fungus`
    // over the nylium within 2 blocks of the cell above.
    let (mut srv, mut c) = boot();
    meal_nylium(&mut srv, &mut c, "crimson_nylium");
    assert!(grown_over(&srv), "crimson vegetation grew over the nylium");
}

#[test]
fn warped_nylium_bonemeal_plants_warped_vegetation() {
    // `NyliumBlock.performBonemeal` (`NyliumBlock`) — the
    // `NYLIUM_BONEMEAL` overlay places the warped vegetation over the nylium.
    let (mut srv, mut c) = boot();
    meal_nylium(&mut srv, &mut c, "warped_nylium");
    assert!(grown_over(&srv), "warped vegetation grew over the nylium");
}

#[test]
fn nylium_random_tick_decays_under_a_solid_top() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 3 200 1 minecraft:crimson_nylium");
    srv.cmd("setblock 3 201 1 minecraft:stone");
    srv.cmd("setblock 5 200 1 minecraft:crimson_nylium");
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // `NyliumBlock.randomTick` (`NyliumBlock`): the open block
    // keeps its nylium (`canBeNylium` — no dampening above), the covered
    // one decays to netherrack.
    for x in [3, 5] {
        let pos = BlockPos::new(x, 200, 1);
        let state = srv.server.overworld().world.block_state(pos);
        let level = srv.server.overworld().id;
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
    }
    assert_eq!(name_at(&srv, BlockPos::new(3, 200, 1)), "minecraft:netherrack", "covered nylium decays");
    assert_eq!(name_at(&srv, BlockPos::new(5, 200, 1)), "minecraft:crimson_nylium", "open nylium stays");
}
