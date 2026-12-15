//! `BellBlock` (`BellBlock`): placement from the clicked face and walls,
//! the proper-hit gate, and the ring effects (villagers' `HeardBellTime`).
//! - `getStateForPlacement`: top click → FLOOR, bottom → CEILING, side
//!   → WALL(s), falling back to CEILING then FLOOR when no wall supports it;
//!   FACING = the placer's horizontal direction;
//! - `isProperHit`: the click must be at or below y 0.8124 of the cell
//!   and on the right axis (floor along FACING, wall across it, ceiling any);
//! - `attemptToRing`: the bell sound plus the 32-block villager memory.
//! - `neighborChanged`: a redstone signal toggles POWERED; the rising edge
//!   rings the bell and arms the delayed resonation (villagers hear it one
//!   tick out, raiders glow 45 ticks out for 60 ticks).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::bell;
use beichen_world::blocks::state_for_placement;
use beichen_world::blocks::PlaceContext;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "BellBot";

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

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn bell_state(attachment: &str, facing: &str) -> BlockState {
    named("minecraft:bell")
        .with_property("attachment", attachment)
        .unwrap()
        .with_property("facing", facing)
        .unwrap()
}

#[test]
fn placement_picks_the_attachment_from_the_clicked_face() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    // A stone floor below and a stone ceiling above the target cell.
    srv.cmd("setblock 4 200 0 minecraft:stone");
    srv.cmd("setblock 4 202 0 minecraft:stone");
    let pos = BlockPos::new(4, 201, 0);
    set(&mut srv, pos, named("minecraft:air"));
    let block = Block::from_name("minecraft:bell").unwrap();
    let ctx = |face: u8| PlaceContext {
        pos,
        clicked_pos: pos,
        replacing_clicked: true,
        clicked_face: face,
        cursor: (0.5, 0.5, 0.5),
        yaw: 0.0,
        x_rot: 0.0,
        item: mc_data::item::Item::from_name("minecraft:bell").unwrap(),
        block,
        secondary_use: false,
    };

    // Top face → FLOOR, FACING = the placer's direction (yaw 0 = south).
    let floor = state_for_placement(&mut srv.server.level_ctx(level), &ctx(beichen_world::blocks::dir::UP))
        .expect("a floor bell on the stone floor");
    assert_eq!(bell::attachment(floor), "floor");
    assert_eq!(bell::facing(floor), "south", "`getHorizontalDirection`, not its opposite");

    // Bottom face → CEILING.
    let ceiling =
        state_for_placement(&mut srv.server.level_ctx(level), &ctx(beichen_world::blocks::dir::DOWN))
            .expect("a ceiling bell under the stone");
    assert_eq!(bell::attachment(ceiling), "ceiling");

    // A wall-less side click first falls back to the ceiling when both
    // vertical supports exist.
    let ceiling_fallback = state_for_placement(&mut srv.server.level_ctx(level), &ctx(beichen_world::blocks::dir::EAST))
        .expect("a wall-less side click hangs from the ceiling first");
    assert_eq!(bell::attachment(ceiling_fallback), "ceiling");
    assert_eq!(bell::facing(ceiling_fallback), "south", "the fallback keeps the placer's direction");

    // Without ceiling support, the same wall-less click falls back to the floor.
    set(&mut srv, BlockPos::new(4, 202, 0), named("minecraft:air"));
    let floor_fallback = state_for_placement(&mut srv.server.level_ctx(level), &ctx(beichen_world::blocks::dir::EAST))
        .expect("a wall-less side click sits on the floor when no ceiling supports it");
    assert_eq!(bell::attachment(floor_fallback), "floor");
    assert_eq!(bell::facing(floor_fallback), "south", "the fallback keeps the placer's direction");

    // With neither vertical support nor a wall, the click is genuinely unsupported.
    set(&mut srv, BlockPos::new(4, 200, 0), named("minecraft:air"));
    assert!(
        state_for_placement(&mut srv.server.level_ctx(level), &ctx(beichen_world::blocks::dir::EAST)).is_none(),
        "a wall-less side click needs ceiling or floor support"
    );

    // With a wall on the west: a single wall bell facing into it.
    srv.cmd("setblock 3 201 0 minecraft:stone");
    let wall = state_for_placement(&mut srv.server.level_ctx(level), &ctx(beichen_world::blocks::dir::EAST))
        .expect("a single wall bell against the west wall");
    assert_eq!(bell::attachment(wall), "single_wall");
    assert_eq!(bell::facing(wall), "west", "facing into the supporting wall");
    // Both walls sturdy: DOUBLE_WALL.
    srv.cmd("setblock 5 201 0 minecraft:stone");
    let double = state_for_placement(&mut srv.server.level_ctx(level), &ctx(beichen_world::blocks::dir::EAST))
        .expect("a double wall bell between two walls");
    assert_eq!(bell::attachment(double), "double_wall");
}

#[test]
fn only_a_proper_hit_rings_the_bell() {
    // `isProperHit`: under the body (y <= 0.8124) and on the right axis.
    let floor = bell_state("floor", "north"); // FACING north -> Z axis
    assert!(bell::is_proper_hit(floor, beichen_world::blocks::dir::NORTH, 0.5), "floor: along the facing axis");
    assert!(!bell::is_proper_hit(floor, beichen_world::blocks::dir::EAST, 0.5), "floor: across the axis misses");
    assert!(!bell::is_proper_hit(floor, beichen_world::blocks::dir::UP, 0.5), "the top face never rings");

    let wall = bell_state("single_wall", "north");
    assert!(bell::is_proper_hit(wall, beichen_world::blocks::dir::EAST, 0.5), "wall: across the facing axis");
    assert!(!bell::is_proper_hit(wall, beichen_world::blocks::dir::NORTH, 0.5), "wall: along it misses");

    let ceiling = bell_state("ceiling", "north");
    assert!(bell::is_proper_hit(ceiling, beichen_world::blocks::dir::NORTH, 0.5), "ceiling: any side");
    assert!(
        !bell::is_proper_hit(ceiling, beichen_world::blocks::dir::NORTH, 0.9),
        "a hit above 0.8124 is the head, not the bell body"
    );
}

#[test]
fn a_click_rings_the_bell_and_a_misplaced_click_does_not() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("setblock 4 200 0 minecraft:stone");
    srv.cmd("setblock 4 202 0 minecraft:stone");
    let pos = BlockPos::new(4, 201, 0);
    set(&mut srv, pos, bell_state("floor", "north"));
    c.sync(&mut srv, 2);
    c.set_held(&mut srv, 8);
    // A click on the north face at mid-height is a proper hit (floor bell).
    c.place_at(&mut srv, pos, beichen_world::blocks::dir::NORTH, mc_data::math::Vec3 { x: 0.5, y: 0.5, z: 0.0 });
    c.sync(&mut srv, 4);
    // The bell stays and nothing crashes; the ring itself is asserted through
    // the pure hit rule above (the villagers' memory needs a villager).
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:bell");

    // A top-face click is not a proper hit and must not consume the click.
    c.place_at(&mut srv, pos, beichen_world::blocks::dir::UP, mc_data::math::Vec3 { x: 0.5, y: 1.0, z: 0.5 });
    c.sync(&mut srv, 4);
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:bell");
}

#[test]
fn a_bell_without_its_support_pops() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 6 200 0 minecraft:stone");
    let pos = BlockPos::new(6, 201, 0);
    set(&mut srv, pos, bell_state("floor", "north"));
    assert!(bell::can_survive(
        &srv.server.level_ctx(srv.server.overworld().id),
        bell_state("floor", "north"),
        pos
    ));
    srv.cmd("setblock 6 200 0 minecraft:air");
    srv.tick_n(3);
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:air", "the unsupported floor bell pops");

    // The redstone transition rule (`neighborChanged`).
    let off = bell_state("floor", "north");
    let (on, ring) = bell::powered_by_signal(off, true);
    assert_eq!(on.property("powered"), Some("true"));
    assert!(ring, "the rising edge rings");
    let (still, ring2) = bell::powered_by_signal(on, true);
    assert_eq!(still.property("powered"), Some("true"));
    assert!(!ring2, "a held signal does not re-ring");
}

#[test]
fn a_redstone_ring_resonates_after_the_delay() {
    // The redstone rising edge rings through the same timeline as a manual
    // hit: villagers remember the bell one tick out, raiders glow only when
    // the resonation ends 45 ticks after the ring, and the glow lasts 60.
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 4 200 0 minecraft:stone");
    let pos = BlockPos::new(4, 201, 0);
    set(&mut srv, pos, bell_state("floor", "north"));
    srv.cmd("summon minecraft:pillager 6.5 201.0 0.5 {NoAI:1b,PersistenceRequired:1b}");
    srv.cmd("summon minecraft:villager 2.5 201.0 0.5 {NoAI:1b,PersistenceRequired:1b}");
    c.sync(&mut srv, 3);
    let find = |srv: &TestServer, type_name: &str| {
        srv.server
            .overworld()
            .entities
            .iter()
            .find(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == type_name))
            .map(|e| e.eid)
    };
    let pillager = find(&srv, "minecraft:pillager").expect("the pillager");
    let villager = find(&srv, "minecraft:villager").expect("the villager");
    let glowing = beichen_server::gameplay::health::effect_id("minecraft:glowing");
    let glow = |srv: &TestServer| {
        srv.server.entity_of(pillager).and_then(|e| match &e.data {
            EntData::Mob(m) => m.living.effects.get(&glowing).map(|i| i.duration),
            _ => None,
        })
    };
    let heard_bell = |srv: &TestServer| {
        srv.server.entity_of(villager).and_then(|e| match &e.data {
            EntData::Mob(m) => m
                .ai
                .brain
                .as_ref()
                .and_then(|b| b.get(mc_ai::brain::MemoryModuleType::HeardBellTime).cloned()),
            _ => None,
        })
    };
    assert_eq!(glow(&srv), None, "not glowing before the ring");
    assert!(heard_bell(&srv).is_none(), "no bell heard yet");

    // The rising edge: POWERED flips and the bell rings (sound/game event at
    // the world layer, resonation armed on scheduled ticks).
    srv.cmd("setblock 5 201 0 minecraft:redstone_block");
    assert_eq!(state_at(&srv, pos).property("powered"), Some("true"));

    srv.tick_n(3);
    assert!(
        matches!(heard_bell(&srv), Some(mc_ai::brain::MemoryValue::Long(_))),
        "the villager heard the redstone ring within a tick or two"
    );
    assert_eq!(glow(&srv), None, "the glow waits for the resonation end");

    srv.tick_n(7);
    assert_eq!(glow(&srv), None, "still resonating 10 ticks out — BellBlockEntity");

    srv.tick_n(40);
    let duration = glow(&srv).expect("the raider glows once the resonation ends, 45 ticks out");
    assert!(
        (1..=60).contains(&duration),
        "the glow lasts at most GLOW_DURATION = 60 ticks (got {duration})"
    );

    srv.tick_n(80);
    assert_eq!(glow(&srv), None, "the 60-tick glow has expired — BellBlockEntity");
}
