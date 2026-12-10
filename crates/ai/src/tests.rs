//! Acceptance tests on a synthetic `GridWorld`.
//! Expected node sequences are derived from vanilla evaluator / A* rules; each
//! assertion cites the Java file:line that produces it.

use mc_data::math::BlockPos;

use crate::action::AiAction;
use crate::control::Controls;
use crate::goal::{Flags, GoalCtx, GoalSelector, TestGoal};
use crate::navigation::PathNavigation;
use crate::random::{LegacyRandom, RandomSource, SimpleRng};
use crate::pathfinder::{
    FlyNodeEvaluator, Node, Path, PathFinder, PathType, WalkNodeEvaluator, find_amphibious_path, find_swim_path,
    find_walk_path, find_walk_path_with, get_path_type_from_state,
};
use crate::world::{GridWorld, PathMob};

fn stone_arena(x1: i32, z1: i32) -> GridWorld {
    let mut w = GridWorld::new();
    w.stone_floor(-2, -6, x1 + 2, z1 + 6, 0);
    w
}

fn walker_at(x: f64, z: f64) -> PathMob {
    let mut m = PathMob::default();
    m.pos.x = x;
    m.pos.y = 1.0;
    m.pos.z = z;
    m.xo = x;
    m.zo = z;
    m.on_ground = true;
    m
}

/// Straight-line A*: start (0,1,0) → dest (5,1,0) on a flat stone floor.
///
/// `WalkNodeEvaluator.getPathTypeStatic` (`WalkNodeEvaluator`) marks
/// OPEN-above-BLOCKED as WALKABLE after `checkNeighbourBlocks`. Cardinal EAST
/// is a neighbor (`getNeighbors` `WalkNodeEvaluator`). `PathFinder`
/// (`PathFinder`) expands with Euclidean `distanceTo` (`Node`)
/// so the cheapest route is five +X steps. Reconstruct (`PathFinder`)
/// prepends `cameFrom` and includes the start node.
#[test]
fn straight_line_path() {
    let w = stone_arena(8, 2);
    let mob = walker_at(0.5, 0.5);
    let path = find_walk_path(&w, &mob, BlockPos::new(5, 1, 0), 256, 32.0, 0, 1.0)
        .expect("path");
    assert!(path.can_reach(), "reachRange 0 + Manhattan 0 at dest — PathFinder");
    let coords = path.node_coords();
    assert_eq!(coords.first(), Some(&(0, 1, 0)));
    assert_eq!(coords.last(), Some(&(5, 1, 0)));
    // Intermediate nodes stay on y=1; x is non-decreasing toward 5.
    for w in coords.windows(2) {
        let dx = (w[1].0 - w[0].0).abs();
        let dy = (w[1].1 - w[0].1).abs();
        let dz = (w[1].2 - w[0].2).abs();
        assert!(dy == 0 && dx + dz >= 1 && dx <= 1 && dz <= 1);
    }
}

/// Wall at x=2, z∈[-1,1], y=1. Direct EAST is BLOCKED
/// (`getPathTypeFromState` `WalkNodeEvaluator` — full collision).
/// Diagonal around the wall is legal (`isDiagonalValid` `WalkNodeEvaluator`).
#[test]
fn path_around_wall() {
    let mut w = stone_arena(8, 6);
    for z in -1..=1 {
        w.set(2, 1, z, "minecraft:stone");
        w.set(2, 2, z, "minecraft:stone");
    }
    let mob = walker_at(0.5, 0.5);
    let path = find_walk_path(&w, &mob, BlockPos::new(4, 1, 0), 512, 64.0, 0, 1.0)
        .expect("path");
    assert!(path.can_reach());
    for (x, y, z) in path.node_coords() {
        assert!(
            !(x == 2 && z >= -1 && z <= 1 && y == 1),
            "path went through wall at ({x},{y},{z})"
        );
    }
    assert_eq!(path.node_coords().last(), Some(&(4, 1, 0)));
}

/// 1-block step: stone at (2,1,0). `findAcceptedNode` (`WalkNodeEvaluator`)
/// sees BLOCKED at feet, `jumpSize = floor(max(1, maxUpStep))` = 1,
/// `tryJumpOn` accepts y+1 WALKABLE. 2-block column is still BLOCKED
/// at y+1 so jumpSize 1 cannot climb (`tryJumpOn` recurse with jumpSize-1=0).
#[test]
fn step_up_one_allowed_two_blocked() {
    let mut w = stone_arena(8, 2);
    w.set(2, 1, 0, "minecraft:stone"); // 1-high step
    let mob = walker_at(0.5, 0.5);
    let up1 = find_walk_path(&w, &mob, BlockPos::new(2, 2, 0), 256, 32.0, 0, 1.0)
        .expect("1-step path");
    assert!(
        up1.can_reach(),
        "1-block step: tryJumpOn WalkNodeEvaluator"
    );
    assert!(up1.node_coords().iter().any(|&(_, y, _)| y == 2));

    let mut w2 = stone_arena(8, 2);
    w2.set(2, 1, 0, "minecraft:stone");
    w2.set(2, 2, 0, "minecraft:stone"); // 2-high
    let up2 = find_walk_path(&w2, &mob, BlockPos::new(2, 3, 0), 256, 32.0, 0, 1.0);
    match up2 {
        None => {}
        Some(p) => assert!(
            !p.can_reach(),
            "2-block step must not be reached (jumpSize=1)"
        ),
    }
}

/// LAVA malus is -1 (`PathType`) so the lava cell is never expanded
/// (`isNeighborValid` requires costMalus >= 0, `WalkNodeEvaluator`).
/// FIRE default malus 16 (`PathType`) is walkable but expensive;
/// FIRE_IN_NEIGHBOR 8 (`checkNeighbourBlocks` `WalkNodeEvaluator`).
#[test]
fn avoid_lava_and_fire() {
    let mut w = stone_arena(10, 6);
    w.set(2, 1, 0, "minecraft:lava");
    let lava_ty = get_path_type_from_state(&w, BlockPos::new(2, 1, 0));
    assert_eq!(lava_ty, PathType::Lava, "WalkNodeEvaluator");
    let mob = walker_at(0.5, 0.5);
    let path = find_walk_path(&w, &mob, BlockPos::new(4, 1, 0), 512, 64.0, 0, 1.0)
        .expect("path around lava");
    assert!(path.can_reach());
    for (x, y, z) in path.node_coords() {
        assert!(
            !(x == 2 && y == 1 && z == 0),
            "walked onto lava"
        );
    }

    let mut wf = stone_arena(10, 6);
    wf.set(2, 1, 0, "minecraft:fire");
    let fire_ty = get_path_type_from_state(&wf, BlockPos::new(2, 1, 0));
    assert_eq!(fire_ty, PathType::Fire, "isBurningBlock NodeEvaluator");
    let pf = find_walk_path(&wf, &mob, BlockPos::new(4, 1, 0), 512, 64.0, 0, 1.0)
        .expect("path");
    assert!(pf.can_reach());
    // Prefer not stepping on FIRE (malus 16) when a 0-malus detour exists.
    let stepped_on_fire = pf.node_coords().iter().any(|&c| c == (2, 1, 0));
    assert!(!stepped_on_fire, "A* costMalus PathFinder avoids FIRE");
}

/// Closed wooden door is `DOOR_WOOD_CLOSED` malus -1 (`WalkNodeEvaluator`)
/// unless `canOpenDoors && canPassDoors` rewrites it to `WALKABLE_DOOR`
/// (`getPathTypeWithinMobBB` `WalkNodeEvaluator`).
/// Fence is `FENCE` malus -1 (`WalkNodeEvaluator`).
#[test]
fn door_and_fence_handling() {
    let mut w = stone_arena(8, 4);
    w.set_props(
        2,
        1,
        0,
        "minecraft:oak_door",
        &[("facing", "east"), ("half", "lower"), ("hinge", "left"), ("open", "false"), ("powered", "false")],
    );
    w.set_props(
        2,
        2,
        0,
        "minecraft:oak_door",
        &[("facing", "east"), ("half", "upper"), ("hinge", "left"), ("open", "false"), ("powered", "false")],
    );
    let ty = get_path_type_from_state(&w, BlockPos::new(2, 1, 0));
    assert_eq!(ty, PathType::DoorWoodClosed, "WalkNodeEvaluator");

    let mob = walker_at(0.5, 0.5);
    let mut eval = WalkNodeEvaluator::new();
    eval.base.can_open_doors = false;
    let around = find_walk_path_with(&mut eval, &w, &mob, BlockPos::new(4, 1, 0), 512, 64.0, 0, 1.0)
        .expect("around closed door");
    assert!(around.can_reach());
    assert!(
        !around.node_coords().iter().any(|&c| c == (2, 1, 0)),
        "closed door is blocked without canOpenDoors"
    );

    let mut eval_open = WalkNodeEvaluator::new();
    eval_open.base.can_open_doors = true;
    eval_open.base.can_pass_doors = true;
    let through = find_walk_path_with(
        &mut eval_open,
        &w,
        &mob,
        BlockPos::new(4, 1, 0),
        512,
        64.0,
        0,
        1.0,
    )
    .expect("through openable door");
    assert!(through.can_reach());
    // WALKABLE_DOOR is a valid neighbor (`isNeighborValid` cost >= 0).
    assert!(
        through.node_coords().iter().any(|&(x, _, z)| x == 2 && z == 0),
        "canOpenDoors → WALKABLE_DOOR WalkNodeEvaluator"
    );

    let mut wf = stone_arena(8, 4);
    wf.set(2, 1, 0, "minecraft:oak_fence");
    assert_eq!(
        get_path_type_from_state(&wf, BlockPos::new(2, 1, 0)),
        PathType::Fence,
        "WalkNodeEvaluator"
    );
    let pf = find_walk_path(&wf, &mob, BlockPos::new(4, 1, 0), 512, 64.0, 0, 1.0).expect("around fence");
    assert!(pf.can_reach());
    assert!(!pf.node_coords().iter().any(|&c| c == (2, 1, 0)));
}

/// `SwimNodeEvaluator.findAcceptedNode` (`SwimNodeEvaluator`) only
/// accepts WATER (or BREACH if allowed). A water corridor yields a straight
/// swim path.
#[test]
fn water_swim_path() {
    let mut w = GridWorld::new();
    for x in -1..=8 {
        for y in 0..=3 {
            for z in -1..=1 {
                w.set(x, y, z, "minecraft:water");
            }
        }
    }
    // Solid walls so we don't breach into air.
    for x in -1..=8 {
        w.set(x, 4, 0, "minecraft:stone");
        w.set(x, -1, 0, "minecraft:stone");
    }
    let mut mob = PathMob::default();
    mob.pos = mc_data::math::Vec3::new(0.5, 1.0, 0.5);
    mob.in_water = true;
    mob.in_liquid = true;
    mob.on_ground = false;
    let path = find_swim_path(&w, &mob, BlockPos::new(5, 1, 0), 256, 32.0, 0, 1.0, false)
        .expect("swim path");
    assert!(path.can_reach(), "SwimNodeEvaluator WATER accepted");
    assert_eq!(path.node_coords().last().map(|c| (c.0, c.2)), Some((5, 0)));
}

/// `PathFinder.findPath` breaks when `++count >= maxVisitedNodes * multiplier`
/// (`PathFinder`). With multiplier 0 (or tiny cap) the search cannot
/// reach a distant target.
#[test]
fn max_visited_nodes_cap() {
    let w = stone_arena(16, 2);
    let mob = walker_at(0.5, 0.5);
    let dest = BlockPos::new(12, 1, 0);
    let full = find_walk_path(&w, &mob, dest, 256, 64.0, 0, 1.0).expect("full");
    assert!(full.can_reach());

    let capped = find_walk_path(&w, &mob, dest, 2, 64.0, 0, 1.0);
    match capped {
        None => {}
        Some(p) => assert!(
            !p.can_reach() || p.node_count() < full.node_count(),
            "maxVisitedNodesMultiplier PathFinder"
        ),
    }
    // multiplier 0 → adjusted cap 0, first ++count >= 0 is true immediately
    // after increment... count starts 0, ++count makes 1, 1>=0 breaks after first pop.
    let zero = find_walk_path(&w, &mob, dest, 32, 64.0, 0, 0.0);
    match zero {
        None => {}
        Some(p) => assert!(!p.can_reach() || p.node_count() <= 1),
    }
}

/// Higher-priority (lower numeric) MOVE goal replaces a running MOVE goal
/// (`WrappedGoal.canBeReplacedBy` `WrappedGoal`,
/// `GoalSelector.tick` `GoalSelector`). LOOK does not conflict
/// with MOVE so both run (`goalCanBeReplacedForAllFlags` only checks the
/// candidate's flags).
#[test]
fn goal_selector_priority_and_flags() {
    let mut sel = GoalSelector::new();
    let mut low = TestGoal::new(Flags::MOVE);
    low.can_use = true;
    let mut high = TestGoal::new(Flags::MOVE);
    high.can_use = false; // not ready yet
    let look = TestGoal::new(Flags::LOOK);

    let low_id = sel.add_goal(2, Box::new(low));
    let high_id = sel.add_goal(1, Box::new(high));
    let look_id = sel.add_goal(2, Box::new(look));

    let world = GridWorld::new();
    let mut mob = PathMob::default();
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = Controls::default();
    let mut actions: Vec<AiAction> = Vec::new();
    let mut rng = SimpleRng::new(1);
    let mut ctx = GoalCtx {
        mob: &mut mob,
        world: &world,
        nav: &mut nav,
        controls: &mut controls,
        actions: &mut actions,
        random: &mut rng,
        sensing: None,
    };
    sel.tick(&mut ctx);
    assert!(sel.is_running(low_id), "low MOVE starts — GoalSelector");
    assert!(!sel.is_running(high_id));
    assert!(sel.is_running(look_id), "LOOK does not conflict with MOVE");

    let mut sel = GoalSelector::new();
    let mut low = TestGoal::new(Flags::MOVE);
    low.can_use = true;
    let mut high = TestGoal::new(Flags::MOVE);
    high.can_use = true;
    let look = TestGoal::new(Flags::LOOK);
    let low_id = sel.add_goal(2, Box::new(low));
    let high_id = sel.add_goal(1, Box::new(high));
    let look_id = sel.add_goal(3, Box::new(look));
    sel.tick(&mut ctx);
    assert!(
        sel.is_running(high_id),
        "priority 1 replaces priority 2 — WrappedGoal"
    );
    assert!(
        !sel.is_running(low_id),
        "lower MOVE stopped when flags locked — GoalSelector"
    );
    assert!(sel.is_running(look_id), "non-conflicting LOOK still runs");
}

/// `Mob.serverAiStep` (`Mob`): odd `(tickCount+id)` ticks only
/// call `tickRunningGoals(false)`, which skips goals that do not
/// `requiresUpdateEveryTick`. `Goal.adjustedTickDelay` halves waits
/// (`Goal`).
#[test]
fn goal_tick_rate_every_other_tick() {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    /// Counts `Goal.tick` calls through a shared handle (the selector owns the boxed goal).
    struct Counting {
        every_tick: bool,
        ticks: Arc<AtomicU32>,
    }
    impl crate::goal::Goal for Counting {
        fn can_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
            true
        }
        fn requires_update_every_tick(&self) -> bool {
            self.every_tick
        }
        fn tick(&mut self, _ctx: &mut GoalCtx<'_>) {
            self.ticks.fetch_add(1, Ordering::SeqCst);
        }
        fn flags(&self) -> Flags {
            Flags::MOVE
        }
    }

    let mut sel = GoalSelector::new();
    let ticks = Arc::new(AtomicU32::new(0));
    let id = sel.add_goal(1, Box::new(Counting { every_tick: false, ticks: ticks.clone() }));
    let world = GridWorld::new();
    let mut mob = PathMob::default();
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = Controls::default();
    let mut actions: Vec<AiAction> = Vec::new();
    let mut rng = SimpleRng::new(1);
    let mut ctx = GoalCtx {
        mob: &mut mob,
        world: &world,
        nav: &mut nav,
        controls: &mut controls,
        actions: &mut actions,
        random: &mut rng,
        sensing: None,
    };
    // tick_count=0, id=1 → tick_count>1 is false → full tick(): the goal starts and runs.
    sel.server_ai_step(0, 1, &mut ctx);
    assert!(sel.is_running(id));
    let after_full = ticks.load(Ordering::SeqCst);
    assert!(after_full >= 1, "a full tick ticks the running goal (Goal.tick via tickRunningGoals(true))");

    // tick_count=3, entity 0 → 3 odd and > 1 → tickRunningGoals(false): this goal does not require every tick.
    sel.server_ai_step(3, 0, &mut ctx);
    assert_eq!(ticks.load(Ordering::SeqCst), after_full, "an odd tick skips a goal that does not require every tick");
    assert!(sel.is_running(id));

    // tick_count=4, entity 0 → even → full tick again.
    sel.server_ai_step(4, 0, &mut ctx);
    assert_eq!(ticks.load(Ordering::SeqCst), after_full + 1, "an even tick ticks the running goal");

    assert_eq!(crate::goal::reduced_tick_delay(20), 10, "Goal");
    assert_eq!(crate::goal::reduced_tick_delay(1), 1);
}

#[test]
fn path_type_from_state_air_is_open() {
    let w = GridWorld::new();
    assert_eq!(
        get_path_type_from_state(&w, BlockPos::new(0, 1, 0)),
        PathType::Open,
        "WalkNodeEvaluator"
    );
}

/// `WalkNodeEvaluator.getPathTypeFromState` — `WalkNodeEvaluator`:
/// 26.2 widens the pointed-dripstone-only check to the whole
/// `#minecraft:speleothems` tag (pointed dripstone, sulfur spike), so every
/// speleothem is `DAMAGE_CAUTIOUS`.
#[test]
fn speleothems_are_damage_cautious() {
    let mut w = stone_arena(4, 4);
    w.set(2, 1, 0, "minecraft:sulfur_spike");
    assert_eq!(
        get_path_type_from_state(&w, BlockPos::new(2, 1, 0)),
        PathType::DamageCautious,
        "BlockTags.SPELEOTHEMS — WalkNodeEvaluator"
    );
    w.set(2, 1, 0, "minecraft:pointed_dripstone");
    assert_eq!(
        get_path_type_from_state(&w, BlockPos::new(2, 1, 0)),
        PathType::DamageCautious,
        "pointed dripstone stays DAMAGE_CAUTIOUS — WalkNodeEvaluator"
    );
}

/// `PathNavigation.followThePath` — `PathNavigation` — the
/// reached-node check uses `getMaxVerticalDistanceToWaypoint` (1.0,
/// `PathNavigation`; 0.5 for water-bound,
/// `WaterBoundPathNavigation`).
#[test]
fn waypoint_vertical_tolerance_per_navigation() {
    let w = stone_arena(4, 4);
    let mut node = Node::new(0, 1, 0);
    node.path_type = PathType::Open;
    // A one-node path: `shouldTargetNextNodeInDirection` is false at the last
    // node, so `advance()` happens only through the close-enough check.
    let path = Path::new(vec![node], BlockPos::new(0, 1, 0), true);

    // 0.7 above the node: inside the 1.0 ground tolerance → advance.
    let mut mob = walker_at(0.5, 0.5);
    mob.pos.y = 1.7;
    let mut nav = PathNavigation::ground(16.0);
    nav.path = Some(path.clone());
    nav.follow_the_path(&w, &mut mob);
    assert_eq!(
        nav.path.as_ref().unwrap().next_node_index(),
        1,
        "ground tolerance 1.0 — PathNavigation"
    );

    // The same 0.7 is outside the 0.5 water-bound tolerance → no advance.
    let mut mob = walker_at(0.5, 0.5);
    mob.pos.y = 1.7;
    let mut nav = PathNavigation::water_bound(16.0, false);
    nav.path = Some(path.clone());
    nav.follow_the_path(&w, &mut mob);
    assert_eq!(
        nav.path.as_ref().unwrap().next_node_index(),
        0,
        "water-bound tolerance 0.5 — WaterBoundPathNavigation"
    );
}

/// A solid target (a lectern on the floor) at reach 0, as `MoveToTargetSink.tryComputePath`
/// asks for it (`createPath(targetPos, 0)`, MoveToTargetSink). The lectern's own node
/// is not walkable, so the search ends at the closest reachable node: the walkable tile beside
/// it that minimises the distance to the target (PathFinder, the unreached branch).
#[test]
fn solid_target_path_ends_at_the_walkable_tile_beside_it() {
    let mut w = stone_arena(8, 6);
    w.set_props(0, 1, 1, "minecraft:lectern", &[("facing", "north"), ("has_book", "false"), ("powered", "false")]);
    let mob = walker_at(2.2, 1.7);
    let path = find_walk_path(&w, &mob, BlockPos::new(0, 1, 1), 256, 32.0, 0, 1.0).expect("path");
    assert_eq!(path.node_coords().first(), Some(&(2, 1, 1)));
    assert!(!path.can_reach(), "the lectern node is solid");
    assert_eq!(path.node_coords().last(), Some(&(1, 1, 1)), "the nearest walkable tile beside the lectern");
}

/// Drive the navigation for real: follow the path for 200 ticks, snapping the mob to the move
/// control's wanted position each tick. Where does a villager's walk to a lectern end?
#[test]
fn walk_to_solid_target_ends_beside_it() {
    let mut w = stone_arena(8, 6);
    w.set_props(0, 1, 1, "minecraft:lectern", &[("facing", "north"), ("has_book", "false"), ("powered", "false")]);
    let mut mob = walker_at(2.2, 1.7);
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = Controls::default();
    let path = find_walk_path(&w, &mob, BlockPos::new(0, 1, 1), 256, 32.0, 0, 1.0).expect("path");
    nav.move_to(&w, &mob, Some(path), 0.4);
    for _ in 0..200 {
        nav.tick(&w, &mut mob, &mut controls);
        let (x, y, z) = (controls.move_control.wanted_x, controls.move_control.wanted_y, controls.move_control.wanted_z);
        if controls.move_control.operation == crate::control::MoveOp::MoveTo {
            mob.pos.x = x;
            mob.pos.y = y;
            mob.pos.z = z;
        }
    }
    assert!(nav.is_done(), "the walk ends");
    assert_eq!(
        (mob.pos.x.floor() as i32, mob.pos.y.floor() as i32, mob.pos.z.floor() as i32),
        (1, 1, 1),
        "the walk stops on the walkable tile beside the lectern (vanilla's closest reachable node)"
    );
}

/// `CollisionGetter.noCollision` walks the one-block margin (`BlockCollisions`): an oak fence is 1.5 high, so
/// its top reaches into the cell above and blocks a box standing there, though that cell itself holds no block.
#[test]
fn no_collision_sees_a_fence_reaching_up_from_the_cell_below() {
    use crate::world::MobWorld;
    use mc_data::math::Aabb;
    let mut w = GridWorld::new();
    w.set_props(0, 0, 0, "minecraft:oak_fence", &[]);
    assert!(
        !w.no_collision(Aabb::new(0.3, 1.0, 0.3, 0.7, 2.8, 0.7)),
        "the fence top (y 1.5) reaches into a box standing at y 1.0 in the cell above"
    );
    assert!(
        w.no_collision(Aabb::new(0.3, 1.6, 0.3, 0.7, 3.4, 0.7)),
        "a box above the fence top is clear"
    );
}

/// `WaterBoundPathNavigation.isStableDestination` is "not solid-render at the node", and
/// `AmphibiousPathNavigation.isStableDestination` is "not air below"; the ground rule (solid below) does not
/// apply to either.
#[test]
fn water_bound_and_amphibious_navigation_judge_stable_destinations_their_own_way() {
    use crate::navigation::NavKind;
    use crate::world::MobWorld;
    use mc_data::math::BlockPos;
    let mut w = GridWorld::new();
    w.set_props(0, 0, 0, "minecraft:water", &[]);
    let mut swimmer = PathMob::default();
    swimmer.nav_kind = NavKind::WaterBound;
    assert!(
        w.is_stable_destination(&swimmer, BlockPos::new(5, 5, 5)),
        "a water-bound mob may stop in an open cell over open air (WaterBoundPathNavigation)"
    );
    let mut amphibious = PathMob::default();
    amphibious.nav_kind = NavKind::Amphibious;
    assert!(
        w.is_stable_destination(&amphibious, BlockPos::new(0, 1, 0)),
        "an amphibious mob may stop where the block below is water, not air (AmphibiousPathNavigation)"
    );
}

fn swimmer_at(x: f64, y: f64, z: f64) -> PathMob {
    let mut m = PathMob::default();
    m.pos = mc_data::math::Vec3::new(x, y, z);
    m.in_water = true;
    m.in_liquid = true;
    m.on_ground = false;
    m
}

/// `AmphibiousNodeEvaluator.getStart` (`AmphibiousNodeEvaluator`): a mob in water starts at
/// `floor(minY + 0.5)` of its box, not where the walk start would sink it. The water column is 20 deep over a stone
/// floor at y=0, so the walk start would fall to y=1 and the search would swim up from there.
#[test]
fn amphibious_start_in_water_is_the_box_not_the_seabed() {
    let mut w = GridWorld::new();
    w.stone_floor(-2, -2, 8, 2, 0);
    for x in -1..=6 {
        for y in 1..=20 {
            for z in -1..=1 {
                w.set(x, y, z, "minecraft:water");
            }
        }
    }
    for (feet_y, start_y) in [(10.0, 10), (10.6, 11)] {
        let mob = swimmer_at(0.5, feet_y, 0.5);
        let path = find_amphibious_path(&w, &mob, &[BlockPos::new(5, start_y, 0)], 32.0, 0, 512, 1.0)
            .expect("amphibious path");
        assert!(path.can_reach());
        assert_eq!(
            path.node_coords().first(),
            Some(&(0, start_y, 0)),
            "AmphibiousNodeEvaluator: start at floor(minY + 0.5) = {start_y} for feet at {feet_y}"
        );
    }
}

/// `AmphibiousNodeEvaluator.prepare` (`AmphibiousNodeEvaluator`) sets the mob's walkable malus to 6, its
/// water border malus to 4 and its water malus to 0, and `done` restores them. The search reads them from a
/// prepared copy, so the start node (water over stone, `WATER_BORDER`) costs 4, swim nodes cost 0 and land nodes 6.
#[test]
fn amphibious_search_costs_come_from_the_prepared_malus() {
    let mut w = GridWorld::new();
    w.stone_floor(-2, -2, 12, 2, 0);
    for x in 0..=5 {
        for y in 1..=3 {
            for z in -1..=1 {
                w.set(x, y, z, "minecraft:water");
            }
        }
    }
    let mob = swimmer_at(0.5, 1.0, 0.5);
    let path = find_amphibious_path(&w, &mob, &[BlockPos::new(10, 1, 0)], 32.0, 0, 512, 1.0)
        .expect("amphibious path");
    assert!(path.can_reach());
    let start = &path.nodes[0];
    assert_eq!(start.path_type, PathType::WaterBorder, "water over stone is WATER_BORDER (AmphibiousNodeEvaluator)");
    assert_eq!(start.cost_malus, 4.0, "WATER_BORDER malus 4 (AmphibiousNodeEvaluator)");
    let mut saw_water = false;
    let mut saw_walkable = false;
    for n in &path.nodes {
        match n.path_type {
            PathType::Water => {
                saw_water = true;
                assert_eq!(n.cost_malus, 0.0, "WATER malus 0 (AmphibiousNodeEvaluator)");
            }
            PathType::Walkable => {
                saw_walkable = true;
                assert_eq!(n.cost_malus, 6.0, "WALKABLE malus 6 (AmphibiousNodeEvaluator)");
            }
            _ => {}
        }
    }
    assert!(saw_water && saw_walkable, "the route swims out and walks onto the land target");
    assert_eq!(mob.pathfinding_malus(PathType::Walkable), 0.0, "the caller's mob keeps its own malus");
}

/// `PathFinder.findPath` clears its open set before the evaluator prepares (`PathFinder`). A search cut short by
/// the visit cap leaves nodes in the open set; a later search on the same finder must match a fresh finder.
#[test]
fn a_reused_path_finder_starts_with_an_empty_open_set() {
    let w = stone_arena(16, 2);
    let mob = walker_at(0.5, 0.5);
    let dest = BlockPos::new(12, 1, 0);
    let fresh = find_walk_path(&w, &mob, dest, 256, 32.0, 0, 1.0).expect("fresh path");
    let mut finder = PathFinder::new(256);
    let mut cut = WalkNodeEvaluator::new();
    let _ = finder.find_path(&mut cut, &w, &mob, &[dest], 32.0, 0, 0.05);
    let mut eval = WalkNodeEvaluator::new();
    let reused = finder.find_path(&mut eval, &w, &mob, &[dest], 32.0, 0, 1.0).expect("reused path");
    assert_eq!(reused.node_coords(), fresh.node_coords());
    assert_eq!(reused.can_reach(), fresh.can_reach());
}

/// `FlyNodeEvaluator.getNeighbors` (`FlyNodeEvaluator`): the neighbours include the corner diagonals, so a
/// flier one block away on all three axes reaches the target in one step: the start and the target only.
#[test]
fn fly_corner_diagonal_is_one_step() {
    let mut w = GridWorld::new();
    w.stone_floor(-4, -4, 4, 4, 63);
    let mut mob = PathMob::default();
    mob.pos = mc_data::math::Vec3::new(0.5, 64.0, 0.5);
    mob.bb_width = 0.55;
    mob.bb_height = 0.5;
    let mut eval = FlyNodeEvaluator::new();
    let path = PathFinder::new(256)
        .find_path(&mut eval, &w, &mob, &[BlockPos::new(1, 65, 1)], 32.0, 0, 1.0)
        .expect("flier path");
    assert!(path.can_reach());
    assert_eq!(path.node_count(), 2, "the corner diagonal is a neighbour: start and target only");
}

/// `FlyNodeEvaluator.getPathType` (`FlyNodeEvaluator`): a fence under the mob's own block is not a fence for
/// the mob, so the cell above it reads as open.
#[test]
fn fly_fence_under_the_mob_is_open() {
    let mut w = GridWorld::new();
    w.stone_floor(-2, -2, 2, 2, 62);
    w.set(0, 63, 0, "minecraft:oak_fence");
    let mut mob = PathMob::default();
    mob.pos = mc_data::math::Vec3::new(0.5, 63.0, 0.5);
    mob.bb_width = 0.55;
    mob.bb_height = 0.5;
    let mut eval = FlyNodeEvaluator::new();
    eval.prepare(&mob);
    assert_eq!(eval.get_path_type(&w, 0, 64, 0), PathType::Open);
    eval.done();
}

/// `FlyNodeEvaluator.getStart` (`FlyNodeEvaluator`): a flier whose own cell is stone takes a startable candidate
/// from its box (`iteratePathfindingStartNodeCandidatePositions`, `FlyNodeEvaluator`).
#[test]
fn fly_start_inside_stone_moves_to_a_startable_candidate() {
    let mut w = GridWorld::new();
    w.stone_floor(-2, -2, 2, 2, 63);
    w.set(0, 64, 0, "minecraft:stone");
    let mut mob = PathMob::default();
    mob.pos = mc_data::math::Vec3::new(0.5, 64.0, 0.5);
    mob.bb_width = 0.55;
    mob.bb_height = 0.5;
    let mut eval = FlyNodeEvaluator::new();
    eval.prepare(&mob);
    let start = eval.get_start(&w, &mob);
    let node: Node = eval.walk.base.arena[start].clone();
    assert!(node.cost_malus >= 0.0, "the start node must be startable, got malus {}", node.cost_malus);
    assert_ne!((node.x, node.y, node.z), (0, 64, 0));
    eval.done();
}

/// `LegacyRandomSource` is `java.util.Random` (`LegacyRandomSource`, `BitRandomSource.nextInt`): `new Random(42)`
/// draws 0 for `nextInt(10)`.
#[test]
fn legacy_random_matches_java_util_random() {
    let mut r = LegacyRandom::new(42);
    assert_eq!(r.next_int(10), 0);
}
