//! `PitcherCropBlock` (`PitcherCropBlock`) over `DoublePlantBlock` +
//! `BonemealableBlock`:
//! - growth: the `CropBlock.getGrowthSpeed` roll grows one
//!   `AGE` step; from `AGE >= 3` (`isDouble`) the crop writes
//!   its UPPER half too (`grow`, flags 2/3);
//! - `canSurvive` over `mayPlaceOn` (
//!   `#supports_crops`) and `DoublePlantBlock.canSurvive`
//!   (`DoublePlantBlock`): the lower needs light + crop soil,
//!   the upper its lower;
//! - `updateShape` over `DoublePlantBlock.updateShape`
//!   : the pair pops when its other half goes;
//! - bonemeal: `isValidBonemealTarget`/`performBonemeal` grow
//!   the lower half (`BONEMEAL_INCREASE`);
//! - `entityInside`: a ravager under `mobGriefing` destroys
//!   the crop.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "PitcherBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn crop(age: u32, half: &str) -> BlockState {
    named("minecraft:pitcher_crop")
        .with_property("age", &age.to_string())
        .unwrap()
        .with_property("half", half)
        .unwrap()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = state_at(srv, pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

#[test]
fn bonemeal_grows_one_age_step_at_a_time_into_the_double_stage() {
    let (mut srv, _c) = boot();
    let floor = BlockPos::new(2, 200, 0);
    let lower = BlockPos::new(2, 201, 0);
    set(&mut srv, floor, named("minecraft:farmland"));
    set(&mut srv, lower, crop(0, "lower"));
    let level = srv.server.overworld().id;

    // `performBonemeal` (`PitcherCropBlock`) → `grow(lower, 1)`
    //  — one step per bonemeal, deterministic
    // (`isBonemealSuccess` is `true`).
    for age in 1..=4u32 {
        assert!(
            beichen_server::gameplay::bonemeal::grow_crop(&mut srv.server, level, lower),
            "age {} is a bonemeal target",
            age - 1
        );
        let st = state_at(&srv, lower);
        let want = age.to_string();
        assert_eq!(st.property("age"), Some(want.as_str()), "one step per bonemeal");
        if age >= 3 {
            // `isDouble`: the UPPER half joins at age 3.
            let upper = state_at(&srv, BlockPos::new(2, 202, 0));
            assert_eq!(upper.block().name(), "minecraft:pitcher_crop", "the upper half joins");
            assert_eq!(upper.property("half"), Some("upper"));
            assert_eq!(upper.property("age"), st.property("age"));
        }
    }
    // `canGrow` — a max-age crop is not a target.
    assert!(
        !beichen_server::gameplay::bonemeal::grow_crop(&mut srv.server, level, lower),
        "age 4 is the cap"
    );
    assert_eq!(state_at(&srv, lower).property("age"), Some("4"));
}

#[test]
fn random_tick_grows_a_step_and_the_pair_pops_without_its_other_half() {
    let (mut srv, _c) = boot();
    let floor = BlockPos::new(2, 200, 0);
    let lower = BlockPos::new(2, 201, 0);
    set(&mut srv, floor, named("minecraft:farmland"));
    set(&mut srv, lower, crop(0, "lower"));
    // `randomTick`: `nextInt((int)(25/speed) + 1) == 0` — a
    // step is due well inside 1000 random ticks (speed >= 1 → p >= 1/26).
    for _ in 0..1000 {
        random_tick(&mut srv, lower);
        if state_at(&srv, lower).property("age") == Some("1") {
            break;
        }
    }
    assert_eq!(state_at(&srv, lower).property("age"), Some("1"), "the random tick grows one step");

    // `updateShape` over `DoublePlantBlock.updateShape`
    // (`DoublePlantBlock`): a single-stage crop pops when the
    // soil goes; a double-stage UPPER pops when its LOWER goes.
    set(&mut srv, lower, crop(3, "lower"));
    let upper = BlockPos::new(2, 202, 0);
    set(&mut srv, upper, crop(3, "upper"));
    let level = srv.server.overworld().id;
    {
        // The soil goes (`canSurvive` reads the world below).
        set(&mut srv, floor, BlockState::AIR);
        let lower_state = state_at(&srv, lower);
        let out = beichen_world::blocks::update_shape(
            &mut srv.server.level_ctx(level),
            lower,
            lower_state,
            beichen_world::blocks::dir::DOWN,
            floor,
            BlockState::AIR,
        );
        assert_eq!(out.block().name(), "minecraft:air", "the lower pops on lost soil");
    }
    {
        // The lower goes (`DoublePlantBlock.updateShape` pair check).
        set(&mut srv, lower, BlockState::AIR);
        let upper_state = state_at(&srv, upper);
        let out = beichen_world::blocks::update_shape(
            &mut srv.server.level_ctx(level),
            upper,
            upper_state,
            beichen_world::blocks::dir::DOWN,
            lower,
            BlockState::AIR,
        );
        assert_eq!(out.block().name(), "minecraft:air", "the upper pops without its lower");
    }
}

#[test]
fn a_ravager_under_mob_griefing_destroys_the_crop() {
    let (mut srv, mut c) = boot();
    let floor = BlockPos::new(6, 200, 0);
    let cell = BlockPos::new(6, 201, 0);
    set(&mut srv, floor, named("minecraft:farmland"));
    set(&mut srv, cell, crop(3, "lower"));
    set(&mut srv, BlockPos::new(6, 202, 0), crop(3, "upper"));

    let before: std::collections::HashSet<i32> =
        srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let out = srv.cmd("summon minecraft:ravager 6.5 201.0 0.5 {}");
    assert!(out.contains("Summoned"), "summon ravager failed: {out}");
    assert!(
        srv.server.overworld().entities.iter().any(|e| !before.contains(&e.eid)),
        "the ravager spawned"
    );
    c.sync(&mut srv, 10);
    // `PitcherCropBlock.entityInside` (`PitcherCropBlock`):
    // `destroyBlock(pos, true, entity)` — the crop (and its upper half) is
    // gone under the ravager.
    assert_eq!(
        state_at(&srv, cell).block().name() != "minecraft:pitcher_crop",
        true,
        "the ravager destroyed the crop"
    );
}

#[test]
fn max_age_gates_growth_and_uppers_are_never_randomly_ticked() {
    let (mut srv, _c) = boot();
    let floor = BlockPos::new(2, 200, 0);
    let lower = BlockPos::new(2, 201, 0);
    set(&mut srv, floor, named("minecraft:farmland"));
    let upper = BlockPos::new(2, 202, 0);

    // `isRandomlyTicking` (`PitcherCropBlock`) = `LOWER && !
    // isMaxAge` — the per-state `randomly_ticking` data flag,
    // the gate `ServerLevel.tickChunk` (`ServerLevel`) checks
    // before ever dispatching `randomTick`. This is the "an upper half
    // never grows on its own" property.
    set(&mut srv, lower, crop(3, "lower"));
    set(&mut srv, upper, crop(3, "upper"));
    assert_eq!(state_at(&srv, lower).physics().randomly_ticking, true, "a growing lower ticks");
    assert_eq!(state_at(&srv, upper).physics().randomly_ticking, false, "an upper never ticks on its own");
    set(&mut srv, lower, crop(4, "lower"));
    assert_eq!(state_at(&srv, lower).physics().randomly_ticking, false, "a max-age crop never ticks");

    // `isMaxAge` inside `canGrow`: even a
    // force-dispatched `randomTick` never writes a max-age
    // crop, whatever the growth roll does.
    for _ in 0..30 {
        random_tick(&mut srv, lower);
    }
    assert_eq!(state_at(&srv, lower).property("age"), Some("4"), "a max-age crop holds");

    // `randomTick` has NO half/max guard of its own — the
    // gate is the scheduler flag above. Force-dispatching the body on an
    // UPPER half is vanilla's degenerate `grow` case: `grow`
    // writes the state it was handed at the pos it was handed (`min(age +
    // increase, 4)`), so the upper's own `AGE` advances 3 → 4 and the
    // `HALF` property is never touched (`grow` only ever `setValue(AGE)` /
    // `setValue(HALF, UPPER)` on its double-stage write). Loop until the
    // `nextInt((int)(25 / speed) + 1) == 0` roll lands (`CropBlock.getGrowthSpeed`,
    // `CropBlock`, speed 1.0 here — the sibling growth test
    // uses the same loop-until-landed pattern).
    set(&mut srv, lower, crop(3, "lower"));
    set(&mut srv, upper, crop(3, "upper"));
    for _ in 0..1000 {
        random_tick(&mut srv, upper);
        if state_at(&srv, upper).property("age") == Some("4") {
            break;
        }
    }
    assert_eq!(
        state_at(&srv, upper).property("age"),
        Some("4"),
        "`grow` writes the dispatched state's age (`PitcherCropBlock`)"
    );
    assert_eq!(
        state_at(&srv, upper).property("half"),
        Some("upper"),
        "`grow` never flips the half it was handed"
    );
}
