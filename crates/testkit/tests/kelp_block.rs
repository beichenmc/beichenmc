//! `KelpBlock` + `KelpPlantBlock` (`KelpBlock`, `KelpPlantBlock`)
//! — the UP-growing `GrowingPlantHeadBlock`/`GrowingPlantBodyBlock` pair:
//! - `getStateForPlacement` (`KelpBlock`): full water at the
//!   place cell only; `GrowingPlantBlock.getStateForPlacement`
//!   writes `kelp_plant` when kelp-family is above, else a head with
//!   `AGE = random.nextInt(25)` (`GrowingPlantHeadBlock`).
//! - `randomTick` (`GrowingPlantHeadBlock`, p = 0.14,
//!   `KelpBlock`): a water *block* above grows a head one age
//!   older (`getGrowIntoState`, `cycle(AGE)`) and the shape pass
//!   converts this cell to `kelp_plant` (`updateShape`).
//! - `canSurvive` (`GrowingPlantBlock` + `canAttachTo`
//!   `KelpBlock`): below is kelp-family or a sturdy UP face,
//!   never `#cannot_support_kelp` (magma_block). A lost support schedules
//!   the delay-1 destroy (`GrowingPlantBlock.tick`), leaving the
//!   cell's water source (`getFluidState`, `KelpBlock`).
//! - The bonemeal triple (`GrowingPlantHeadBlock`,
//!   `GrowingPlantBodyBlock`, `KelpBlock` = one
//!   block per meal): the body delegates to its column head
//!   (`getHeadPos`, `BlockUtil.getTopConnectedBlock`).

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{place, PlaceContext};
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::BlockPos;

const N: &str = "KelpBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    state_at(srv, pos).block().name().to_string()
}

fn age_at(srv: &TestServer, pos: BlockPos) -> Option<i32> {
    state_at(srv, pos).property("age")?.parse().ok()
}

/// Drive the `BlockState.randomTick` dispatch once at `pos`.
fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = srv.server.overworld().world.block_state(pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

/// A `PlaceContext` for the kelp item writing `pos` (replace-clicked).
fn kelp_ctx(pos: BlockPos) -> PlaceContext {
    PlaceContext {
        pos,
        clicked_pos: pos,
        replacing_clicked: true,
        clicked_face: 1,
        cursor: (0.5, 1.0, 0.5),
        yaw: 0.0,
        x_rot: 0.0,
        item: Item::from_name("minecraft:kelp").unwrap(),
        block: Block::from_name("minecraft:kelp").unwrap(),
        secondary_use: false,
    }
}

fn placement_at(srv: &mut TestServer, pos: BlockPos) -> Option<BlockState> {
    let level = srv.server.overworld().id;
    place::get_placement_state(&mut srv.server.level_ctx(level), &kelp_ctx(pos))
}

#[test]
fn placement_needs_full_water_and_picks_head_or_plant() {
    let (mut srv, _c) = boot();
    for (x, y, b) in [
        (2, 200, "sand"),
        (4, 200, "sand"),
        (6, 200, "sand"),
        (8, 200, "sand"),
        (10, 200, "magma_block"),
        (2, 201, "water"),
        (4, 201, "water[level=1]"),
        (8, 201, "water"),
        (8, 202, "kelp_plant"),
        (10, 201, "water"),
    ] {
        srv.cmd(&format!("setblock {x} {y} 0 minecraft:{b}"));
    }

    // `KelpBlock.getStateForPlacement` (`KelpBlock`): a full
    // water source at the place cell.
    let head = placement_at(&mut srv, BlockPos::new(2, 201, 0)).expect("water source accepts kelp");
    assert_eq!(head.block().name(), "minecraft:kelp", "a fresh cell grows a head");
    let age: i32 = head.property("age").expect("AGE").parse().expect("int");
    assert!((0..=25).contains(&age), "AGE = random.nextInt(25), got {age}");

    // Flowing water (`isFull()` false) and dry cells refuse the placement.
    assert!(placement_at(&mut srv, BlockPos::new(4, 201, 0)).is_none(), "flowing water refuses");
    assert!(placement_at(&mut srv, BlockPos::new(6, 201, 0)).is_none(), "a dry cell refuses");

    // `GrowingPlantBlock.getStateForPlacement`: kelp-family above the
    // place cell writes the body.
    let body = placement_at(&mut srv, BlockPos::new(8, 201, 0)).expect("water under a plant");
    assert_eq!(body.block().name(), "minecraft:kelp_plant", "kelp above → kelp_plant");

    // `canAttachTo` (`KelpBlock`): `#cannot_support_kelp` is
    // magma_block — `canSurvive` (`GrowingPlantBlock`) refuses
    // the attach and `get_placement_state` drops the state.
    assert!(placement_at(&mut srv, BlockPos::new(10, 201, 0)).is_none(), "magma never supports kelp");
}

#[test]
fn random_tick_grows_one_cell_and_converts_the_head() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 200 0 minecraft:sand");
    srv.cmd("setblock 2 201 0 minecraft:kelp[age=3]");
    srv.cmd("setblock 2 202 0 minecraft:water");

    // `GrowingPlantHeadBlock.randomTick` at `AGE < 25` rolls
    // `nextDouble() < 0.14`; `canGrowInto` (`KelpBlock`) needs
    // the water block above. The draws come off the level's stream — loop
    // until the fixed-sequence roll lands.
    let mut grown = false;
    for _ in 0..500 {
        random_tick(&mut srv, BlockPos::new(2, 201, 0));
        if name_at(&srv, BlockPos::new(2, 202, 0)) == "minecraft:kelp" {
            grown = true;
            break;
        }
    }
    assert!(grown, "a random tick grows the head into the water cell");
    assert_eq!(
        age_at(&srv, BlockPos::new(2, 202, 0)),
        Some(4),
        "getGrowIntoState cycles AGE (3 → 4)"
    );
    assert_eq!(
        name_at(&srv, BlockPos::new(2, 201, 0)),
        "minecraft:kelp_plant",
        "the grown-over head becomes kelp_plant"
    );

    // No water block above (`canGrowInto` false): the tick grows nothing.
    srv.cmd("setblock 4 200 0 minecraft:sand");
    srv.cmd("setblock 4 201 0 minecraft:kelp[age=0]");
    for _ in 0..300 {
        random_tick(&mut srv, BlockPos::new(4, 201, 0));
    }
    assert_eq!(name_at(&srv, BlockPos::new(4, 201, 0)), "minecraft:kelp", "the head stays");
    assert!(state_at(&srv, BlockPos::new(4, 202, 0)).is_air(), "nothing grows into air");
}

#[test]
fn cut_head_makes_the_plant_below_the_new_head() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 200 0 minecraft:sand");
    srv.cmd("setblock 2 201 0 minecraft:kelp_plant");
    srv.cmd("setblock 2 202 0 minecraft:kelp[age=5]");
    srv.tick_n(2);

    // `GrowingPlantBodyBlock.updateShape`: once the cell above stops
    // being kelp-family the body becomes a fresh head
    // (`updateHeadAfterConvertedFromBody` = `AGE = random.nextInt(25)`).
    srv.cmd("setblock 2 202 0 minecraft:air");
    srv.tick_n(2);
    assert_eq!(name_at(&srv, BlockPos::new(2, 201, 0)), "minecraft:kelp", "the body is the new head");
    let age = age_at(&srv, BlockPos::new(2, 201, 0)).expect("a fresh head carries AGE");
    assert!((0..=25).contains(&age), "AGE = random.nextInt(25), got {age}");
}

#[test]
fn lost_support_breaks_the_column_into_water() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 2 200 0 minecraft:sand");
    srv.cmd("setblock 2 201 0 minecraft:kelp[age=7]");
    srv.tick_n(2);

    // `updateShape` schedules the delay-1 destroy tick
    // (`GrowingPlantBlock.tick` → `destroyBlock(pos, true)`), and the
    // break leaves the cell's water source (`KelpBlock.getFluidState`
    // → `createLegacyBlock`).
    srv.cmd("setblock 2 200 0 minecraft:air");
    srv.tick_n(3);
    assert_eq!(name_at(&srv, BlockPos::new(2, 201, 0)), "minecraft:water", "the broken kelp leaves water");

    // `#cannot_support_kelp` (magma_block) pops a body the same way.
    srv.cmd("setblock 4 200 0 minecraft:sand");
    srv.cmd("setblock 4 201 0 minecraft:kelp_plant");
    srv.tick_n(2);
    srv.cmd("setblock 4 200 0 minecraft:magma_block");
    srv.tick_n(3);
    assert_eq!(name_at(&srv, BlockPos::new(4, 201, 0)), "minecraft:water", "magma detaches the body");
}

#[test]
fn bonemeal_grows_one_cell_from_head_or_plant() {
    let (mut srv, mut c) = boot();
    // Random ticks off: a random tick on the head grows it into the water cell above, and the body's bonemeal target
    // is then no longer valid (`GrowingPlantHeadBlock.randomTick`), so the meal is refused and not consumed.
    srv.cmd("gamerule random_tick_speed 0");
    srv.cmd("setblock 2 200 0 minecraft:sand");
    srv.cmd("setblock 2 201 0 minecraft:kelp[age=2]");
    srv.cmd("setblock 2 202 0 minecraft:water");
    srv.cmd("setblock 4 200 0 minecraft:sand");
    srv.cmd("setblock 4 201 0 minecraft:kelp_plant");
    srv.cmd("setblock 4 202 0 minecraft:kelp_plant");
    srv.cmd("setblock 4 203 0 minecraft:kelp[age=1]");
    srv.cmd("setblock 4 204 0 minecraft:water");
    c.sync(&mut srv, 2);
    srv.give(N, "bone_meal", 8);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");

    // `GrowingPlantHeadBlock.performBonemeal` with
    // `getBlocksToGrowWhenBonemealed` = 1 (`KelpBlock`):
    // `state.setValue(AGE, min(AGE + 1, 25))` replaces the water above.
    c.place(&mut srv, BlockPos::new(2, 201, 0), 1);
    c.sync(&mut srv, 3);
    assert_eq!(name_at(&srv, BlockPos::new(2, 202, 0)), "minecraft:kelp", "the meal grows one cell");
    assert_eq!(age_at(&srv, BlockPos::new(2, 202, 0)), Some(3), "AGE = min(2 + 1, 25)");
    assert_eq!(name_at(&srv, BlockPos::new(2, 201, 0)), "minecraft:kelp_plant", "grown-over head converts");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "target consumes one");

    // `GrowingPlantBodyBlock.performBonemeal`: the body delegates to
    // the column head (`getHeadPos`).
    c.place(&mut srv, BlockPos::new(4, 202, 0), 1);
    c.sync(&mut srv, 3);
    assert_eq!(name_at(&srv, BlockPos::new(4, 204, 0)), "minecraft:kelp", "the head grows for the body");
    assert_eq!(age_at(&srv, BlockPos::new(4, 204, 0)), Some(2), "AGE = min(1 + 1, 25)");
    assert_eq!(name_at(&srv, BlockPos::new(4, 203, 0)), "minecraft:kelp_plant", "grown-over head converts");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 2, "the body target consumes one");
}
