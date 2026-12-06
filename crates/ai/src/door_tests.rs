//! `InteractWithDoor` and `closeDoorsThatIHaveOpenedOrPassedThrough` (`InteractWithDoor`),
//! on a stone floor at y=0 with an oak door at x=2 (lower and upper halves).

use mc_data::math::{BlockPos, Vec3};

use crate::action::AiAction;
use crate::brain::{
    DoorBody, DoorWorld, GlobalPos, InteractWithDoorState, close_doors_that_i_have_opened_or_passed_through,
    interact_with_door_tick,
};
use crate::pathfinder::{Node, Path};
use crate::world::GridWorld;

/// A door world: the grid's blocks, one dimension, and a fixed set of walking mobs.
struct Doors {
    grid: GridWorld,
    dimension: u8,
    /// `(entity id, type id, position, (previous node, next node))` of the other mobs.
    walkers: Vec<(i32, u16, Vec3, Option<(Option<BlockPos>, BlockPos)>)>,
}

impl mc_physics::BlockGetter for Doors {
    fn block_state(&self, pos: BlockPos) -> mc_data::block::BlockState {
        self.grid.block_state(pos)
    }
}

impl DoorWorld for Doors {
    fn door_dimension(&self) -> u8 {
        self.dimension
    }
    fn door_entity(&self, id: i32) -> Option<(u16, Vec3)> {
        self.walkers.iter().find(|w| w.0 == id).map(|w| (w.1, w.2))
    }
    fn door_walker_path(&self, id: i32) -> Option<(Option<BlockPos>, BlockPos)> {
        self.walkers.iter().find(|w| w.0 == id).and_then(|w| w.3)
    }
}

const BODY_TYPE: u16 = 1;

/// Stone floor, and an oak door at (2,1,0)/(2,2,0) that is open or shut.
fn doors(open: bool) -> GridWorld {
    let mut g = GridWorld::new();
    g.stone_floor(-2, -2, 8, 2, 0);
    let open = if open { "true" } else { "false" };
    for (half, y) in [("lower", 1), ("upper", 2)] {
        g.set_props(
            2,
            y,
            0,
            "minecraft:oak_door",
            &[("facing", "east"), ("half", half), ("hinge", "left"), ("open", open), ("powered", "false")],
        );
    }
    g
}

fn world(open: bool) -> Doors {
    Doors { grid: doors(open), dimension: 0, walkers: Vec::new() }
}

/// A path through nodes along y=1, z=0 from x=1, with `advanced` nodes already passed.
fn path(advanced: usize, len: i32) -> Path {
    let nodes = (1..=len).map(|x| Node::new(x, 1, 0)).collect();
    let mut p = Path::new(nodes, BlockPos::new(len, 1, 0), false);
    for _ in 0..advanced {
        p.advance();
    }
    p
}

fn body_at(x: f64) -> DoorBody {
    DoorBody { feet: Vec3::new(x, 1.0, 0.5), type_id: BODY_TYPE }
}

fn door_pos() -> BlockPos {
    BlockPos::new(2, 1, 0)
}

fn remembered() -> Vec<GlobalPos> {
    vec![GlobalPos { dimension: 0, pos: door_pos() }]
}

/// `InteractWithDoor`: the door on the next node opens and is remembered; the node it is entering
/// keeps it from closing (`InteractWithDoor`).
#[test]
fn the_door_on_the_next_node_opens_and_is_remembered() {
    let w = world(false);
    let p = path(1, 3);
    let mut st = InteractWithDoorState::default();
    let mut doors = None;
    let mut actions = Vec::new();
    let ran = interact_with_door_tick(&mut st, &w, &body_at(1.5), &p, &mut doors, None, &mut actions);
    assert!(ran, "a started path with a next node runs the behaviour");
    assert_eq!(actions, vec![AiAction::SetDoorOpen { pos: door_pos(), open: true }]);
    assert_eq!(doors, Some(remembered()));
}

/// A door on the next node that is already open is neither opened nor remembered: only a door
/// the behaviour opens itself goes into `DOORS_TO_CLOSE` (`InteractWithDoor`).
#[test]
fn an_open_door_on_the_next_node_is_not_remembered() {
    let w = world(true);
    let p = path(1, 3);
    let mut st = InteractWithDoorState::default();
    let mut doors = None;
    let mut actions = Vec::new();
    interact_with_door_tick(&mut st, &w, &body_at(1.5), &p, &mut doors, None, &mut actions);
    assert!(actions.is_empty(), "the door is open already: {actions:?}");
    assert_eq!(doors, None);
}

/// Walking past a remembered door closes it once the body is 3 blocks or less from it
/// (`closeDoorsThatIHaveOpenedOrPassedThrough`), and forgets it.
#[test]
fn a_passed_door_closes_and_is_forgotten() {
    let w = world(true);
    let mut st = InteractWithDoorState::default();
    let mut doors = Some(remembered());
    let mut actions = Vec::new();
    // The door is the previous node: kept.
    interact_with_door_tick(&mut st, &w, &body_at(2.5), &path(2, 4), &mut doors, None, &mut actions);
    assert!(actions.is_empty());
    assert_eq!(doors, Some(remembered()), "the node the body is leaving keeps the door");
    // Two nodes on: the door is behind the body, 1.25 blocks away.
    interact_with_door_tick(&mut st, &w, &body_at(3.5), &path(3, 4), &mut doors, None, &mut actions);
    assert_eq!(actions, vec![AiAction::SetDoorOpen { pos: door_pos(), open: false }]);
    assert_eq!(doors, Some(Vec::new()), "the closed door is forgotten");
}

/// A remembered door 3 blocks or more away is forgotten without closing (`isDoorTooFarAway`).
#[test]
fn a_door_three_blocks_away_is_forgotten_without_closing() {
    let w = world(true);
    let mut doors = Some(remembered());
    let mut actions = Vec::new();
    close_doors_that_i_have_opened_or_passed_through(
        &w,
        &body_at(5.5),
        0,
        Some(BlockPos::new(4, 1, 0)),
        Some(BlockPos::new(5, 1, 0)),
        doors.as_mut().unwrap(),
        None,
        &mut actions,
    );
    assert!(actions.is_empty(), "{actions:?}");
    assert_eq!(doors, Some(Vec::new()));
}

/// A door remembered in another dimension is forgotten without closing (`isDoorTooFarAway`).
#[test]
fn a_door_in_another_dimension_is_forgotten_without_closing() {
    let w = world(true);
    let mut set = vec![GlobalPos { dimension: 1, pos: door_pos() }];
    let mut actions = Vec::new();
    close_doors_that_i_have_opened_or_passed_through(
        &w,
        &body_at(1.5),
        0,
        None,
        None,
        &mut set,
        None,
        &mut actions,
    );
    assert!(actions.is_empty());
    assert!(set.is_empty());
}

/// `SleepInBed.start` closes the remembered doors with null nodes (`SleepInBed`): an
/// open door within 3 blocks closes; a shut one is only forgotten.
#[test]
fn sleeping_closes_an_open_remembered_door_and_forgets_a_shut_one() {
    let open_world = world(true);
    let mut set = remembered();
    let mut actions = Vec::new();
    close_doors_that_i_have_opened_or_passed_through(
        &open_world,
        &body_at(1.5),
        0,
        None,
        None,
        &mut set,
        None,
        &mut actions,
    );
    assert_eq!(actions, vec![AiAction::SetDoorOpen { pos: door_pos(), open: false }]);
    assert!(set.is_empty());

    let shut_world = world(false);
    let mut set = remembered();
    let mut actions = Vec::new();
    close_doors_that_i_have_opened_or_passed_through(
        &shut_world,
        &body_at(1.5),
        0,
        None,
        None,
        &mut set,
        None,
        &mut actions,
    );
    assert!(actions.is_empty());
    assert!(set.is_empty());
}

/// Another mob of the same type within 2 blocks of the door, whose path runs through it, keeps the
/// door open: the door is forgotten and not closed (`areOtherMobsComingThroughDoor`).
#[test]
fn a_mob_coming_through_the_door_keeps_it_open() {
    let mut w = world(true);
    // The other mob stands next to the door and its path enters it.
    w.walkers.push((7, BODY_TYPE, Vec3::new(2.5, 1.0, 1.5), Some((Some(BlockPos::new(1, 1, 0)), door_pos()))));
    let mut set = remembered();
    let mut actions = Vec::new();
    close_doors_that_i_have_opened_or_passed_through(
        &w,
        &body_at(3.5),
        0,
        Some(BlockPos::new(3, 1, 0)),
        Some(BlockPos::new(4, 1, 0)),
        &mut set,
        Some(&[7]),
        &mut actions,
    );
    assert!(actions.is_empty(), "a mob is coming through: {actions:?}");
    assert!(set.is_empty());
}

/// A mob of another type does not hold the door open.
#[test]
fn a_different_mob_type_does_not_hold_the_door_open() {
    let mut w = world(true);
    w.walkers.push((7, BODY_TYPE + 1, Vec3::new(2.5, 1.0, 1.5), Some((Some(BlockPos::new(1, 1, 0)), door_pos()))));
    let mut set = remembered();
    let mut actions = Vec::new();
    close_doors_that_i_have_opened_or_passed_through(
        &w,
        &body_at(3.5),
        0,
        None,
        None,
        &mut set,
        Some(&[7]),
        &mut actions,
    );
    assert_eq!(actions, vec![AiAction::SetDoorOpen { pos: door_pos(), open: false }]);
}

/// A remembered door that is shut by now is forgotten without an action.
#[test]
fn a_door_already_shut_is_forgotten_without_an_action() {
    let w = world(false);
    let mut set = remembered();
    let mut actions = Vec::new();
    close_doors_that_i_have_opened_or_passed_through(
        &w,
        &body_at(1.5),
        0,
        None,
        None,
        &mut set,
        None,
        &mut actions,
    );
    assert!(actions.is_empty());
    assert!(set.is_empty());
}
