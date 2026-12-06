//! Round-6 block fixes (R6-25, -68, -70, -71, -99, -100, -101, -102, -103):
//! - `TripWireBlock.entityInside` / `checkPressed` (`TripWireBlock`): an entity that
//!   `isIgnoringBlockTriggers()` (bats, marker armor stands) neither presses nor holds a string;
//! - `CauldronInteractions.isUnderWater` (`CauldronInteractions`): water only, not lava;
//! - `PointedDripstoneBlock.canFillCauldron` / `findFillableCauldronBelowStalactiteTip`
//!   (`PointedDripstoneBlock`): source fluid only, and the drip path tests the walked cell;
//! - `DoorBlock.getStateForPlacement` (`DoorBlock`) and `FenceGateBlock.getStateForPlacement`
//!   (`FenceGateBlock`): a signal at the placed cell opens and powers them;
//! - `BigDripleafBlock` / `BigDripleafStemBlock` / `SmallDripleafBlock.performBonemeal`: waterlogging kept
//!   (`isSourceOfType(WATER)`), `canGrowInto` inside the build height;
//! - `BoneMealItem.growWaterPlant` (`BoneMealItem`): the coral biome is read per roll;
//! - `TurtleEggBlock.canDestroyEgg` (`TurtleEggBlock`): a turtle or a bat never breaks an egg.

use beichen_server::gameplay::{bonemeal, cauldron};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{dir, state_for_placement, PlaceContext};
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;

const N: &str = "R6Bot";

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

fn with(name: &str, props: &[(&str, &str)]) -> BlockState {
    let mut s = named(name);
    for (k, v) in props {
        s = s.with_property(k, v).unwrap_or_else(|| panic!("{name}[{k}={v}]"));
    }
    s
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn prop(srv: &TestServer, pos: BlockPos, key: &str) -> String {
    state_at(srv, pos).property(key).unwrap_or("?").to_string()
}

// ---------------------------------------------------------------------------
// R6-25: tripwire and `isIgnoringBlockTriggers`
// ---------------------------------------------------------------------------

const STRING: BlockPos = BlockPos::new(2, 201, 10);

fn tick_string(srv: &mut TestServer) {
    let ctx = &mut srv.server.level_ctx(LevelId::OVERWORLD);
    let state = ctx.level.world.block_state(STRING);
    beichen_world::blocks::tick_scheduled(ctx, STRING, state);
}

/// A pig standing in the string presses it (the control for the NoAI summons below).
#[test]
fn a_pig_inside_the_string_trips_it() {
    let (mut srv, _c) = boot();
    set(&mut srv, STRING, named("minecraft:tripwire"));
    srv.summon("minecraft:pig", 2.5, 201.0, 10.5, "{NoAI:1b}");
    srv.tick_n(6);
    assert_eq!(prop(&srv, STRING, "powered"), "true", "a pig presses the string");
}

/// `Bat.isIgnoringBlockTriggers` (`Bat`) is true: `TripWireBlock.entityInside` →
/// `checkPressed(level, pos, List.of(entity))` does not press for it (`TripWireBlock`).
#[test]
fn a_bat_inside_the_string_does_not_trip_it() {
    let (mut srv, _c) = boot();
    set(&mut srv, STRING, named("minecraft:tripwire"));
    srv.summon("minecraft:bat", 2.5, 201.2, 10.5, "{NoAI:1b}");
    srv.tick_n(10);
    assert_eq!(prop(&srv, STRING, "powered"), "false", "a bat never trips a tripwire");
}

/// `ArmorStand.isIgnoringBlockTriggers() = isMarker()` (`ArmorStand`).
#[test]
fn a_marker_armor_stand_inside_the_string_does_not_trip_it() {
    let (mut srv, _c) = boot();
    set(&mut srv, STRING, named("minecraft:tripwire"));
    srv.summon("minecraft:armor_stand", 2.5, 201.0, 10.5, "{Marker:1b}");
    srv.tick_n(10);
    assert_eq!(prop(&srv, STRING, "powered"), "false", "a marker armor stand never trips a tripwire");
}

/// The scheduled recheck (`TripWireBlock.tick` → `checkPressed(level, pos)`) reads
/// `level.getEntities(null, bounds)` and presses only for entities that do not ignore block triggers: a marker
/// armor stand does not hold a powered string, an ordinary one does.
#[test]
fn the_scheduled_recheck_ignores_marker_armor_stands() {
    let (mut srv, _c) = boot();
    set(&mut srv, STRING, with("minecraft:tripwire", &[("powered", "true")]));
    srv.summon("minecraft:armor_stand", 2.5, 201.0, 10.5, "{Marker:1b,NoGravity:1b}");
    tick_string(&mut srv);
    assert_eq!(prop(&srv, STRING, "powered"), "false", "a marker does not keep the string powered");

    // Control: a normal armor stand in the same cell holds it.
    set(&mut srv, STRING, with("minecraft:tripwire", &[("powered", "true")]));
    srv.summon("minecraft:armor_stand", 2.5, 201.0, 10.5, "{NoGravity:1b}");
    tick_string(&mut srv);
    assert_eq!(prop(&srv, STRING, "powered"), "true", "an ordinary armor stand holds the string");
}

// ---------------------------------------------------------------------------
// R6-68: cauldron under lava
// ---------------------------------------------------------------------------

fn lava_bucket() -> ItemStack {
    ItemStack { item: Item::from_name("minecraft:lava_bucket").unwrap(), count: 1, patch: Default::default() }
}

/// `isUnderWater` is `getFluidState(pos.above()).is(FluidTags.WATER)` (`CauldronInteractions`):
/// lava above the cauldron does not refuse the lava bucket; water does.
#[test]
fn a_lava_bucket_fills_a_cauldron_under_lava_but_not_under_water() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(4, 201, 4);
    set(&mut srv, pos, named("minecraft:cauldron"));
    set(&mut srv, BlockPos::new(4, 202, 4), with("minecraft:lava", &[("level", "0")]));
    srv.give(N, "lava_bucket", 1);
    c.hold(&mut srv, "lava_bucket");
    let eid = srv.eid(N);

    let result = cauldron::use_cauldron(&mut srv.server, eid, 0, pos, &lava_bucket());
    assert_eq!(format!("{result:?}"), "Success", "lava above does not count as water");
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:lava_cauldron");

    // Water above: refused with CONSUME and no fill.
    set(&mut srv, pos, named("minecraft:cauldron"));
    set(&mut srv, BlockPos::new(4, 202, 4), with("minecraft:water", &[("level", "0")]));
    let result = cauldron::use_cauldron(&mut srv.server, eid, 0, pos, &lava_bucket());
    assert_eq!(format!("{result:?}"), "Consume", "water above refuses the fill");
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:cauldron");
}

// ---------------------------------------------------------------------------
// R6-70 / R6-71: pointed dripstone
// ---------------------------------------------------------------------------

fn tip(dir: &str, thickness: &str) -> BlockState {
    with("minecraft:pointed_dripstone", &[("vertical_direction", dir), ("thickness", thickness), ("waterlogged", "false")])
}

/// Stalactite tip at (2,202,0) under a stone ceiling with `fluid` on top at (2,204,0), a cauldron at (2,200,0).
fn drip_scene(srv: &mut TestServer, fluid: BlockState) -> (BlockPos, BlockPos) {
    let cauldron = BlockPos::new(2, 200, 0);
    let tip_pos = BlockPos::new(2, 202, 0);
    set(srv, cauldron, named("minecraft:cauldron"));
    set(srv, tip_pos, tip("down", "tip"));
    set(srv, BlockPos::new(2, 203, 0), named("minecraft:stone"));
    set(srv, BlockPos::new(2, 204, 0), fluid);
    (cauldron, tip_pos)
}

fn drip(srv: &mut TestServer, cauldron: BlockPos, tip_pos: BlockPos) -> BlockState {
    let ctx = &mut srv.server.level_ctx(LevelId::OVERWORLD);
    let state = ctx.level.world.block_state(tip_pos);
    beichen_world::blocks::dripstone::maybe_transfer_fluid(ctx, tip_pos, state, 0.0);
    let cstate = ctx.level.world.block_state(cauldron);
    beichen_world::blocks::tick_scheduled(ctx, cauldron, cstate);
    ctx.level.world.block_state(cauldron)
}

/// `canFillCauldron(fluid)` is `fluid == Fluids.LAVA || fluid == Fluids.WATER` (`PointedDripstoneBlock`):
/// the source singletons. A flowing column fills nothing; the source (control) does.
#[test]
fn flowing_fluid_above_the_stalactite_does_not_fill_a_cauldron() {
    let (mut srv, _c) = boot();
    for (name, flowing) in [("minecraft:water", "minecraft:water_cauldron"), ("minecraft:lava", "minecraft:lava_cauldron")] {
        let (cauldron, tip_pos) = drip_scene(&mut srv, with(name, &[("level", "1")]));
        let after = drip(&mut srv, cauldron, tip_pos);
        assert_eq!(after.block().name(), "minecraft:cauldron", "flowing {name} fills nothing");

        let (cauldron, tip_pos) = drip_scene(&mut srv, with(name, &[("level", "0")]));
        let after = drip(&mut srv, cauldron, tip_pos);
        assert_eq!(after.block().name(), flowing, "the source {name} fills the cauldron");
    }
}

/// `findBlockVertical`'s `pathPredicate.test(mutablePos, state)` (`SpeleothemBlock`) is called with the cell
/// being walked, so a moving piston carrying a full block at (2,201,0) — whose collision shape is its block entity's
/// (`MovingPistonBlock`) — blocks the drip. Before the fix `canDripThrough` read the tip position.
#[test]
fn a_moving_piston_in_the_drip_path_blocks_the_drip() {
    let (mut srv, _c) = boot();
    let (cauldron, tip_pos) = drip_scene(&mut srv, with("minecraft:water", &[("level", "0")]));
    let walked = BlockPos::new(2, 201, 0);
    set(&mut srv, walked, with("minecraft:moving_piston", &[("facing", "up")]));
    let mut piston = beichen_world::piston_moving::MovingPiston::new(named("minecraft:stone"), dir::UP, true, false);
    piston.progress = 0.5;
    piston.progress_o = 0.5;
    srv.server.overworld_mut().world.set_moving_piston(walked, piston);

    let ctx = &mut srv.server.level_ctx(LevelId::OVERWORLD);
    assert_eq!(
        beichen_world::blocks::dripstone::find_fillable_cauldron_below_tip(ctx, tip_pos, true),
        None,
        "the moving piston's block fills the 4px drip column"
    );
    assert_eq!(state_at(&srv, cauldron).block().name(), "minecraft:cauldron");
}

// ---------------------------------------------------------------------------
// R6-99: door and fence gate placement beside power
// ---------------------------------------------------------------------------

fn click(pos: BlockPos, clicked: BlockPos, face: u8, item: &str) -> PlaceContext {
    PlaceContext {
        pos,
        clicked_pos: clicked,
        replacing_clicked: false,
        clicked_face: face,
        cursor: (0.5, 0.5, 0.5),
        yaw: 180.0,
        x_rot: 0.0,
        item: Item::from_name(item).expect(item),
        block: Block::from_name(item).expect(item),
        secondary_use: false,
    }
}

fn place(srv: &mut TestServer, ctx: &PlaceContext) -> BlockState {
    let mut level = srv.server.level_ctx(LevelId::OVERWORLD);
    state_for_placement(&mut level, ctx).expect("placement")
}

#[test]
fn a_door_placed_beside_a_powered_block_is_open_and_powered() {
    let (mut srv, _c) = boot();
    let stone = BlockPos::new(0, 210, 0);
    set(&mut srv, stone, named("minecraft:stone"));
    let ctx = click(BlockPos::new(1, 210, 0), stone, dir::EAST, "minecraft:oak_door");

    let unpowered = place(&mut srv, &ctx);
    assert_eq!(unpowered.property("open"), Some("false"), "no signal: closed");
    assert_eq!(unpowered.property("powered"), Some("false"));

    // `hasNeighborSignal(pos)`.
    set(&mut srv, BlockPos::new(2, 210, 0), named("minecraft:redstone_block"));
    let side = place(&mut srv, &ctx);
    assert_eq!(side.property("open"), Some("true"), "a signal beside the lower half opens the door");
    assert_eq!(side.property("powered"), Some("true"));
    assert_eq!(side.property("half"), Some("lower"));

    // `|| hasNeighborSignal(pos.above())`: power only beside the upper cell.
    set(&mut srv, BlockPos::new(2, 210, 0), BlockState::AIR);
    set(&mut srv, BlockPos::new(2, 211, 0), named("minecraft:redstone_block"));
    let upper = place(&mut srv, &ctx);
    assert_eq!(upper.property("open"), Some("true"), "a signal beside the upper cell opens the door");
    assert_eq!(upper.property("powered"), Some("true"));
}

#[test]
fn a_fence_gate_placed_beside_a_powered_block_is_open_and_powered() {
    let (mut srv, _c) = boot();
    let stone = BlockPos::new(0, 210, 0);
    set(&mut srv, stone, named("minecraft:stone"));
    let ctx = click(BlockPos::new(1, 210, 0), stone, dir::EAST, "minecraft:oak_fence_gate");

    let unpowered = place(&mut srv, &ctx);
    assert_eq!(unpowered.property("open"), Some("false"));
    assert_eq!(unpowered.property("powered"), Some("false"));

    set(&mut srv, BlockPos::new(2, 210, 0), named("minecraft:redstone_block"));
    let powered = place(&mut srv, &ctx);
    assert_eq!(powered.property("open"), Some("true"), "a signal at the placed cell opens the gate");
    assert_eq!(powered.property("powered"), Some("true"));
}

// ---------------------------------------------------------------------------
// R6-100 / R6-101: bonemeal dripleaf
// ---------------------------------------------------------------------------

fn dirt_below(srv: &mut TestServer, pos: BlockPos) {
    set(srv, BlockPos::new(pos.x, pos.y - 1, pos.z), named("minecraft:dirt"));
}

/// `SmallDripleafBlock.performBonemeal` (`SmallDripleafBlock`) → `placeWithRandomHeight`:
/// `BigDripleafStemBlock.place(level, pos, level.getFluidState(pos), facing)` keeps the waterlogged lower half's water
/// (`fluidState.isSourceOfType(WATER)`), and the upper half's water source stays in the next cell.
#[test]
fn bonemeal_on_a_waterlogged_small_dripleaf_keeps_the_water() {
    let (mut srv, _c) = boot();
    let lower = BlockPos::new(24, 201, 0);
    let upper = BlockPos::new(24, 202, 0);
    dirt_below(&mut srv, lower);
    set(&mut srv, lower, with("minecraft:small_dripleaf", &[("half", "lower"), ("waterlogged", "true"), ("facing", "east")]));
    set(&mut srv, upper, with("minecraft:small_dripleaf", &[("half", "upper"), ("waterlogged", "true"), ("facing", "east")]));

    assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, lower), "the small dripleaf is a target");
    let bottom = state_at(&srv, lower);
    assert_eq!(bottom.block().name(), "minecraft:big_dripleaf_stem");
    assert_eq!(bottom.property("waterlogged"), Some("true"), "the stem keeps the lower half's water");
    let next = state_at(&srv, upper);
    assert!(
        matches!(next.block().name(), "minecraft:big_dripleaf_stem" | "minecraft:big_dripleaf"),
        "the upper cell grew: {}",
        next.block().name()
    );
    assert_eq!(next.property("waterlogged"), Some("true"), "the upper half's water source stays");
}

/// `BigDripleafStemBlock.performBonemeal` (`BigDripleafStemBlock`): the stem written over the head keeps
/// the head's fluid (`place(level, headPos, level.getFluidState(headPos), facing)`).
#[test]
fn bonemeal_on_a_stem_under_a_waterlogged_head_keeps_the_water() {
    let (mut srv, _c) = boot();
    let stem = BlockPos::new(26, 201, 0);
    let head = BlockPos::new(26, 202, 0);
    dirt_below(&mut srv, stem);
    set(&mut srv, stem, with("minecraft:big_dripleaf_stem", &[("facing", "east"), ("waterlogged", "false")]));
    set(&mut srv, head, with("minecraft:big_dripleaf", &[("facing", "east"), ("waterlogged", "true")]));

    assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, stem), "the stem is a target");
    let old_head = state_at(&srv, head);
    assert_eq!(old_head.block().name(), "minecraft:big_dripleaf_stem");
    assert_eq!(old_head.property("waterlogged"), Some("true"), "the old head's water source is kept");
    assert_eq!(state_at(&srv, BlockPos::new(26, 203, 0)).block().name(), "minecraft:big_dripleaf");
}

/// `BigDripleafBlock.canGrowInto` = `isInsideBuildHeight(pos) && canReplace` (`BigDripleafBlock`): a leaf
/// at the build ceiling (y 319) is no bonemeal target, and a small dripleaf one cell below never grows a headless stem.
#[test]
fn bonemeal_at_the_build_ceiling_grows_nothing_headless() {
    let (mut srv, _c) = boot();
    let leaf = BlockPos::new(28, 319, 0);
    dirt_below(&mut srv, leaf);
    set(&mut srv, leaf, with("minecraft:big_dripleaf", &[("facing", "east")]));
    assert!(!bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, leaf), "no room above the ceiling leaf");
    assert_eq!(state_at(&srv, leaf).block().name(), "minecraft:big_dripleaf", "the leaf is unchanged");

    // A small dripleaf at y 318: the plant has room for the stem and one head, never more.
    for attempt in 0..8 {
        let lower = BlockPos::new(30, 318, 0);
        let upper = BlockPos::new(30, 319, 0);
        dirt_below(&mut srv, lower);
        set(&mut srv, lower, with("minecraft:small_dripleaf", &[("half", "lower"), ("facing", "east")]));
        set(&mut srv, upper, with("minecraft:small_dripleaf", &[("half", "upper"), ("facing", "east")]));
        assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, lower));
        assert_eq!(state_at(&srv, lower).block().name(), "minecraft:big_dripleaf_stem", "attempt {attempt}");
        assert_eq!(
            state_at(&srv, upper).block().name(),
            "minecraft:big_dripleaf",
            "attempt {attempt}: the topmost cell is the head, not a headless stem"
        );
    }
}

// ---------------------------------------------------------------------------
// R6-102: bonemeal coral biome per roll
// ---------------------------------------------------------------------------

/// `BoneMealItem.growWaterPlant` reads the biome at each roll's walked `testPos` (`BoneMealItem`). The
/// clicked cell's biome is not coral-producing but every neighbouring biome cell is: the walk finds corals. Before the
/// fix the clicked cell's biome decided all 128 rolls and no coral ever grew.
#[test]
fn the_coral_biome_is_read_at_each_rolls_cell() {
    let (mut srv, _c) = boot();
    let warm = mc_data::synced::entry_id("minecraft:worldgen/biome", "minecraft:warm_ocean").expect("warm_ocean");
    let plains = mc_data::synced::entry_id("minecraft:worldgen/biome", "minecraft:plains").expect("plains");
    assert!(
        mc_data::tags::sorted("minecraft:worldgen/biome", "minecraft:produces_corals_from_bonemeal")
            .is_some_and(|ids| ids.binary_search(&warm).is_ok() && ids.binary_search(&plains).is_err()),
        "warm_ocean produces corals, plains does not"
    );
    srv.cmd("fill 2 201 2 14 206 14 minecraft:water");
    {
        let world = &mut srv.server.overworld_mut().world;
        for x in (0..16).step_by(4) {
            for z in (0..16).step_by(4) {
                for y in (200..212).step_by(4) {
                    assert!(world.set_biome(BlockPos::new(x, y, z), warm));
                }
            }
        }
        assert!(world.set_biome(BlockPos::new(8, 201, 8), plains));
    }
    let click = BlockPos::new(8, 201, 8);
    assert!(bonemeal::grow_water_plant(&mut srv.server, LevelId::OVERWORLD, click, None));

    let mut corals = 0;
    for x in 2..=14 {
        for y in 201..=206 {
            for z in 2..=14 {
                let name = state_at(&srv, BlockPos::new(x, y, z)).block().name();
                if name.contains("coral") || name.contains("sea_pickle") {
                    corals += 1;
                }
            }
        }
    }
    assert!(corals > 0, "rolls that walked into the coral biome planted corals");
}

// ---------------------------------------------------------------------------
// R6-103: turtles do not break turtle eggs
// ---------------------------------------------------------------------------

/// `TurtleEggBlock.canDestroyEgg` (`TurtleEggBlock`) refuses a `Turtle`: twenty turtles each standing on
/// their own egg for 300 ticks leave every egg intact, while the same twenty pigs (a `1/100` break roll per tick for
/// any other living mob) break most of theirs. `NoAI` mobs do not fall, so each is pinned on its egg's top
/// (`7/16` high) with `on_ground` set — the flag `applyEffectsFromBlocks` gates `stepOn` on.
#[test]
fn turtles_standing_on_turtle_eggs_never_break_them() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 0 201 20 19 201 24 minecraft:sand");
    let stand = |srv: &mut TestServer, kind: &str, z: i32| {
        for x in 0..20 {
            set(srv, BlockPos::new(x, 202, z), with("minecraft:turtle_egg", &[("eggs", "1")]));
            let eid = srv.summon(kind, x as f64 + 0.5, 202.4375, z as f64 + 0.5, "{NoAI:1b}");
            srv.server.entity_of_mut(eid).expect("mob").on_ground = true;
        }
    };
    stand(&mut srv, "minecraft:turtle", 20);
    stand(&mut srv, "minecraft:pig", 24);
    srv.tick_n(300);
    let broken = |srv: &TestServer, z: i32| {
        (0..20).filter(|x| state_at(srv, BlockPos::new(*x, 202, z)).block().name() != "minecraft:turtle_egg").count()
    };
    assert!(broken(&srv, 24) > 0, "control: a pig on an egg breaks it");
    assert_eq!(broken(&srv, 20), 0, "no turtle broke an egg");
}
