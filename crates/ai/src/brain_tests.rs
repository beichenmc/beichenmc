//! Brain behaviour tests (`brain.rs`) on a synthetic `GridWorld`: the
//! `StopAttackingIfTargetInvalid` overloads (`StopAttackingIfTargetInvalid`)
//! and the brain-aware `SetEntityLookTarget` predicate (`SetEntityLookTarget`).

use mc_data::math::Vec3;

use crate::action::AiAction;
use crate::brain::{
    set_entity_look_target_if, stop_attacking_if_target_invalid,
    stop_attacking_if_target_invalid_with, BehaviorControl, BehaviorStatus, Brain, BrainEnv,
    MemoryModuleType, MemoryStatus, MemoryValue, NearestVisibleLivingEntities,
};
use crate::control::Controls;
use crate::navigation::PathNavigation;
use crate::random::SimpleRng;
use crate::world::{EntityRef, GridWorld, MobWorld, PathMob};

/// A living target at `pos`, as the entity snapshot builds it.
fn target(id: i32, pos: Vec3) -> EntityRef {
    EntityRef {
        id,
        pos,
        eye_y: pos.y + 1.62,
        is_player: true,
        is_alive: true,
        can_be_seen_by_anyone: true,
        can_be_seen_as_enemy: true,
        invisible: false,
        visibility_percent: 1.0,
        mob_visibility: None,
        is_spectator: false,
        is_allied: false,
        cat_resting: false,
        llama_strength: None,
        type_id: 0,
        tame: None,
        type_name: "minecraft:player",
        health: 20.0,
        is_creative: false,
        discrete: false,
        has_last_hurt_mob: false,
        target_id: None,
        main_hand: mc_data::item::Item::AIR,
        off_hand: mc_data::item::Item::AIR,
        armor: [mc_data::item::Item::AIR; 4],
        x_rot: 0.0,
        y_rot: 0.0,
        age: 0,
        is_baby: false,
        is_in_love: false,
        is_panicking: false,
        hoglin_can_be_hunted: false,
        item: None,
        can_attack: true,
        bb_width: 0.6,
        bb_height: 1.8,
        sheep_blue: false,
        item_has_pickup_delay: false,
        item_in_water: false,
    }
}

fn never_stop(_: &Brain, _: &PathMob, _: &dyn MobWorld, _: &EntityRef) -> bool {
    false
}

fn always_stop(_: &Brain, _: &PathMob, _: &dyn MobWorld, _: &EntityRef) -> bool {
    true
}

/// The warden's erase callback shape: report the erased target through the
/// action buffer (vanilla `onTargetInvalid` → `clearAnger`).
fn report_erased(_: &mut Brain, _: &PathMob, env: &mut BrainEnv<'_>, t: &EntityRef) {
    env.actions.push(AiAction::WardenClearAnger { target: t.id });
}

/// A brain holding an attack target that has been out of reach since tick 0.
fn chasing_brain() -> Brain {
    let mut brain = Brain::new();
    brain.register_memory(MemoryModuleType::AttackTarget);
    brain.register_memory(MemoryModuleType::CantReachWalkTargetSince);
    brain.set(MemoryModuleType::AttackTarget, MemoryValue::Entity(7));
    brain.set(MemoryModuleType::CantReachWalkTargetSince, MemoryValue::Long(0));
    brain
}

/// Runs `behavior` once at `timestamp` and returns the actions it queued.
fn run_once(
    behavior: &mut dyn BehaviorControl,
    world: &GridWorld,
    brain: &mut Brain,
    timestamp: i64,
) -> Vec<AiAction> {
    let mut mob = PathMob::default();
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = Controls::default();
    let mut actions = Vec::new();
    let mut rng = SimpleRng::new(1);
    let mut env = BrainEnv {
        world,
        nav: &mut nav,
        controls: &mut controls,
        actions: &mut actions,
        rng: &mut rng,
    };
    behavior.try_start(brain, &mut mob, &mut env, timestamp);
    actions
}

fn world_with_target() -> GridWorld {
    let mut world = GridWorld::new();
    world.entities.push(target(7, Vec3::new(3.0, 1.0, 0.0)));
    world
}

/// `StopAttackingIfTargetInvalid.create(stop, onErased, false)`: the target
/// out of reach for more than 200 ticks is kept, where the default overload
/// (`canGrowTiredOfTryingToReachTarget = true`) drops it.
#[test]
fn stop_variant_without_tired_check_keeps_target_past_timeout() {
    let world = world_with_target();

    let mut kept = chasing_brain();
    let mut behavior = stop_attacking_if_target_invalid_with(never_stop, report_erased, false);
    let actions = run_once(&mut behavior, &world, &mut kept, 1000);
    assert_eq!(kept.get_entity(MemoryModuleType::AttackTarget), Some(7));
    assert!(actions.is_empty(), "no erase, so no callback: {actions:?}");

    let mut dropped = chasing_brain();
    let mut default = stop_attacking_if_target_invalid(never_stop);
    run_once(&mut default, &world, &mut dropped, 1000);
    assert_eq!(dropped.get_entity(MemoryModuleType::AttackTarget), None);
}

/// Inside the 200-tick window the tired check is off for both overloads, so the
/// variant keeps the target there too.
#[test]
fn stop_variant_keeps_target_inside_timeout() {
    let world = world_with_target();
    let mut brain = chasing_brain();
    let mut behavior = stop_attacking_if_target_invalid_with(never_stop, report_erased, false);
    run_once(&mut behavior, &world, &mut brain, 150);
    assert_eq!(brain.get_entity(MemoryModuleType::AttackTarget), Some(7));
}

/// The erase callback runs before the attack target is erased, and it sees
/// the target that is being dropped.
#[test]
fn erase_callback_runs_before_the_target_is_erased() {
    let world = world_with_target();
    let mut brain = chasing_brain();
    let mut behavior = stop_attacking_if_target_invalid_with(always_stop, report_erased, false);
    let actions = run_once(&mut behavior, &world, &mut brain, 10);
    assert_eq!(actions, vec![AiAction::WardenClearAnger { target: 7 }]);
    assert_eq!(brain.get_entity(MemoryModuleType::AttackTarget), None);
}

/// `SetEntityLookTarget` with a brain-aware predicate (`isTarget`,
/// `WardenAi`): the closest visible entity is skipped unless it
/// is the brain's attack target, so the farther attack target is looked at.
#[test]
fn look_target_predicate_reads_the_attack_target() {
    let mut world = GridWorld::new();
    world.entities.push(target(3, Vec3::new(1.0, 1.0, 0.0)));
    world.entities.push(target(9, Vec3::new(4.0, 1.0, 0.0)));
    let mut brain = Brain::new();
    brain.register_memory(MemoryModuleType::LookTarget);
    brain.register_memory(MemoryModuleType::NearestVisibleLivingEntities);
    brain.register_memory(MemoryModuleType::AttackTarget);
    brain.set(MemoryModuleType::AttackTarget, MemoryValue::Entity(9));
    brain.set(
        MemoryModuleType::NearestVisibleLivingEntities,
        MemoryValue::NearestVisible(NearestVisibleLivingEntities { ids: vec![3, 9] }),
    );
    let mut behavior = set_entity_look_target_if(
        |brain: &Brain, _mob: &PathMob, e: &EntityRef| {
            brain.get_entity(MemoryModuleType::AttackTarget) == Some(e.id)
        },
        24.0,
    );
    run_once(&mut behavior, &world, &mut brain, 0);
    match brain.get(MemoryModuleType::LookTarget) {
        Some(MemoryValue::LookTarget(t)) => assert_eq!(t.entity_id, Some(9)),
        other => panic!("expected a look target on entity 9, got {other:?}"),
    }
}

/// A `DoNothing`-style child: runs for `ticks` and records its starts.
fn timed_child(ticks: i32) -> Box<dyn BehaviorControl> {
    let mut b = crate::brain::do_nothing(ticks, ticks);
    b.name = "Child";
    Box::new(b)
}

/// `GateBehavior.tryStart` (`GateBehavior`): the entry condition
/// gates the group. With `IS_SNIFFING` set the `RunOne` refuses and starts no
/// child; cleared, it runs one child and reports RUNNING.
#[test]
fn run_one_entry_gate_blocks_while_sniffing() {
    let world = GridWorld::new();
    let mut brain = Brain::new();
    brain.register_memory(MemoryModuleType::IsSniffing);
    brain.set(MemoryModuleType::IsSniffing, MemoryValue::Unit);
    let mut gate = crate::brain::RunOne::gated(
        vec![(MemoryModuleType::IsSniffing, MemoryStatus::ValueAbsent)],
        vec![(timed_child(30), 1)],
    );
    let mut mob = PathMob::default();
    let (started, _) = {
        let mut nav = PathNavigation::ground(16.0);
        let mut controls = Controls::default();
        let mut actions = Vec::new();
        let mut rng = SimpleRng::new(3);
        let mut env = BrainEnv {
            world: &world,
            nav: &mut nav,
            controls: &mut controls,
            actions: &mut actions,
            rng: &mut rng,
        };
        (gate.try_start(&mut brain, &mut mob, &mut env, 0), ())
    };
    assert!(!started, "IS_SNIFFING present: the gate refuses");
    assert_eq!(gate.status(), BehaviorStatus::Stopped);
    assert!(gate.children.iter().all(|(c, _)| c.status() == BehaviorStatus::Stopped));

    brain.erase(MemoryModuleType::IsSniffing);
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = Controls::default();
    let mut actions = Vec::new();
    let mut rng = SimpleRng::new(3);
    let mut env = BrainEnv {
        world: &world,
        nav: &mut nav,
        controls: &mut controls,
        actions: &mut actions,
        rng: &mut rng,
    };
    assert!(gate.try_start(&mut brain, &mut mob, &mut env, 0), "IS_SNIFFING absent: the gate runs");
    assert_eq!(gate.status(), BehaviorStatus::Running);
    assert_eq!(
        gate.children.iter().filter(|(c, _)| c.status() == BehaviorStatus::Running).count(),
        1,
        "RUN_ONE starts exactly one child"
    );
}

/// `RunOne` with `RUN_ONE` (`GateBehavior`): the first child that
/// accepts runs; the others stay stopped, and the group stops once the running
/// child finishes (`GateBehavior.tickOrStop`).
#[test]
fn run_one_stops_when_its_running_child_finishes() {
    let world = GridWorld::new();
    let mut brain = Brain::new();
    let mut gate = crate::brain::RunOne::new(vec![(timed_child(5), 1), (timed_child(5), 1)]);
    let mut mob = PathMob::default();
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = Controls::default();
    let mut actions = Vec::new();
    let mut rng = SimpleRng::new(9);
    let mut env = BrainEnv {
        world: &world,
        nav: &mut nav,
        controls: &mut controls,
        actions: &mut actions,
        rng: &mut rng,
    };
    assert!(gate.try_start(&mut brain, &mut mob, &mut env, 0));
    assert_eq!(gate.children.iter().filter(|(c, _)| c.status() == BehaviorStatus::Running).count(), 1);
    gate.tick_or_stop(&mut brain, &mut mob, &mut env, 1);
    assert_eq!(gate.status(), BehaviorStatus::Running);
    gate.tick_or_stop(&mut brain, &mut mob, &mut env, 100);
    assert_eq!(gate.status(), BehaviorStatus::Stopped, "no running child left");
}

/// `MoveToTargetSink.tick` (`MoveToTargetSink`): the path is recomputed once the walk target's block
/// moved more than 2 blocks (`distSqr(...) > 4.0`, a `double`) from the block the path was made for. The squared
/// distance is taken in `i32` by the port, so a target that jumps 65536 blocks (`65536^2` wraps to 0) kept the stale
/// path: no recompute ran, and the `CantReachWalkTargetSince` memory it writes stayed unset.
#[test]
fn move_to_target_sink_repaths_after_a_far_teleport_of_the_target() {
    use crate::brain::{move_to_target_sink, LookTarget, WalkTarget};
    let arena = |target_x: f64| {
        let mut world = GridWorld::new();
        world.stone_floor(-2, -6, 12, 6, 0);
        world.entities.push(target(7, Vec3::new(target_x, 1.0, 0.5)));
        world
    };
    let mut brain = Brain::new();
    brain.register_memory(MemoryModuleType::WalkTarget);
    brain.register_memory(MemoryModuleType::Path);
    brain.register_memory(MemoryModuleType::CantReachWalkTargetSince);
    let walk_target = WalkTarget {
        target: LookTarget { pos: Vec3::new(5.5, 1.0, 0.5), block_pos: mc_data::math::BlockPos::new(5, 1, 0), entity_id: Some(7) },
        speed_modifier: 1.0,
        close_enough_dist: 0,
    };
    brain.set(MemoryModuleType::WalkTarget, MemoryValue::WalkTarget(walk_target));
    let mut sink = move_to_target_sink(100, 200);
    let mut mob = PathMob::default();
    mob.pos = Vec3::new(0.5, 1.0, 0.5);
    mob.on_ground = true;
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = Controls::default();
    let mut actions = Vec::new();
    let mut rng = SimpleRng::new(3);
    let near = arena(5.5);
    {
        let mut env =
            BrainEnv { world: &near, nav: &mut nav, controls: &mut controls, actions: &mut actions, rng: &mut rng };
        assert!(sink.try_start(&mut brain, &mut mob, &mut env, 0), "the first path to the target at x=5 starts the sink");
    }
    assert!(
        !brain.has_memory(MemoryModuleType::CantReachWalkTargetSince),
        "the path to the reachable target leaves the cant-reach memory unset"
    );
    // The target is teleported 65536 blocks east: `(65541 - 5)^2` is `2^32`, which wraps to 0 in `i32`.
    let far = arena(65541.5);
    {
        let mut env =
            BrainEnv { world: &far, nav: &mut nav, controls: &mut controls, actions: &mut actions, rng: &mut rng };
        sink.tick_or_stop(&mut brain, &mut mob, &mut env, 1);
    }
    assert!(
        brain.has_memory(MemoryModuleType::CantReachWalkTargetSince),
        "the target moved more than 2 blocks, so the path was recomputed (and the far target is out of reach)"
    );
}

/// `MoveToTargetSink.reachedTarget` (`MoveToTargetSink`): reached is the
/// target block centre within `closeEnoughDist` of the body
/// (`closerToCenterThan`), not Manhattan block distance. A body in the
/// neighbouring cell (Manhattan 1, centre distance squared 1.25 at
/// close 1) has NOT reached the target: the sink must start the walk
/// into the target cell and keep the walk target, instead of erasing
/// it on the spot (the adjacent-cell strand that stopped
/// `HarvestFarmland` reaping a ripe crop one cell east).
#[test]
fn move_to_target_sink_walks_into_the_target_cell_from_the_neighbouring_cell() {
    use crate::brain::{move_to_target_sink, LookTarget, WalkTarget};
    let mut world = GridWorld::new();
    world.stone_floor(-2, -6, 12, 6, 0);
    let mut brain = Brain::new();
    brain.register_memory(MemoryModuleType::WalkTarget);
    brain.register_memory(MemoryModuleType::Path);
    brain.register_memory(MemoryModuleType::CantReachWalkTargetSince);
    brain.set(
        MemoryModuleType::WalkTarget,
        MemoryValue::WalkTarget(WalkTarget {
            target: LookTarget::block(mc_data::math::BlockPos::new(1, 1, 0)),
            speed_modifier: 0.5,
            close_enough_dist: 1,
        }),
    );
    let mut mob = PathMob::default();
    mob.pos = Vec3::new(0.5, 1.0, 0.5);
    mob.on_ground = true;
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = Controls::default();
    let mut actions = Vec::new();
    let mut rng = SimpleRng::new(3);
    let mut sink = move_to_target_sink(100, 200);
    {
        let mut env = BrainEnv {
            world: &world,
            nav: &mut nav,
            controls: &mut controls,
            actions: &mut actions,
            rng: &mut rng,
        };
        assert!(
            sink.try_start(&mut brain, &mut mob, &mut env, 0),
            "centre distance squared 1.25 >= close 1: not reached, the sink starts the walk"
        );
    }
    assert!(
        brain.has_memory(MemoryModuleType::WalkTarget),
        "the walk target survives until the body is within the close radius of the centre"
    );
}
