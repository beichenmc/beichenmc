//! Acceptance tests for the goal runtime (`MobAi::server_ai_step` + goals).
//!
//! The harness is a miniature server: `MobAi::server_ai_step` in the vanilla
//! order, then the parts of `LivingEntity.tick`/`travel` the AI depends on
//! (using-item counter, ground travel with entity collision, game time).
//! Every assertion cites the Java file:line that produces the behavior.

use mc_data::item::Item;
use mc_data::math::{Aabb, Vec3};

use crate::action::{AiAction, AlertRecipients};
use crate::goal::{Goal, GoalCtx};
use crate::goals::{
    FleeSunGoal, HurtByTargetGoal, NearestAttackableTargetGoal, PolarBearHurtByTargetGoal,
    RandomStrollGoal, SlimeAttackGoal,
    RangedAttackGoal, RangedBowAttackGoal, RangedKind, TargetKind, ZombieAttackGoal, OwnerTargetRule, owner_target_wanted,
    EndermanFreezeWhenLookedAt, HoldGroundAttackGoal,
};
use crate::mob::MobAi;
use crate::navigation::PathNavigation;
use crate::random::SimpleRng;
use crate::world::{EntityRef, GridWorld, MobWorld, PathMob, entity_box};

/// `EntityType` protocol id (`mc_data::registry`).
fn entity_type(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).expect("entity type") as u16
}

/// Player snapshot as the server would hand it to the AI.
fn player_at(x: f64, y: f64, z: f64, id: i32) -> EntityRef {
    EntityRef {
        id,
        pos: Vec3::new(x, y, z),
        eye_y: y + 1.62,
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
        type_id: entity_type("minecraft:player"),
        tame: None,
        type_name: "minecraft:player",
        health: 20.0,
        is_creative: false,
        discrete: false,
        has_last_hurt_mob: false,
        target_id: None,
        main_hand: Item::AIR,
        off_hand: Item::AIR,
        armor: [Item::AIR; 4],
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

/// Flat-world mob standing on `floor_y` (`pos.y == floor_y + 1`).
fn grounded_mob(x: f64, z: f64, floor_y: i32, type_name: &str) -> PathMob {
    let mut mob = PathMob::default();
    mob.pos = Vec3::new(x, floor_y as f64 + 1.0, z);
    mob.xo = mob.pos.x;
    mob.zo = mob.pos.z;
    mob.on_ground = true;
    mob.eid = 7;
    mob.type_id = entity_type(type_name);
    mob.follow_range = 16.0;
    mob.movement_speed = 0.23;
    mob.head_item = Item::AIR;
    mob
}

/// Miniature server: world + mob + AI + deferred actions + RNG.
struct Harness {
    world: GridWorld,
    mob: PathMob,
    ai: MobAi,
    actions: Vec<AiAction>,
    rng: SimpleRng,
    /// Carried horizontal delta movement (`LivingEntity.travel` friction).
    delta: Vec3,
}

impl Harness {
    fn new(world: GridWorld, mob: PathMob) -> Self {
        Self {
            world,
            mob,
            ai: MobAi::default(),
            actions: Vec::new(),
            rng: SimpleRng::new(1),
            delta: Vec3::ZERO,
        }
    }

    fn ctx(&mut self) -> GoalCtx<'_> {
        GoalCtx {
            mob: &mut self.mob,
            world: &self.world,
            nav: &mut self.ai.navigation,
            controls: &mut self.ai.controls,
            actions: &mut self.actions,
            random: &mut self.rng,
            sensing: None,
        }
    }

    /// One full tick: `MobAi::server_ai_step` then the living-entity tick.
    fn step(&mut self) -> Vec<AiAction> {
        self.mob.tick_count += 1;
        self.world.game_time += 1;
        self.ai
            .server_ai_step(&mut self.mob, &self.world, &mut self.rng, &mut self.actions);
        self.living_tick();
        std::mem::take(&mut self.actions)
    }

    /// One tick for a single goal driven like a `GoalSelector` of its own.
    fn step_goal(&mut self, goal: &mut dyn Goal, running: &mut bool) -> Vec<AiAction> {
        self.mob.tick_count += 1;
        self.world.game_time += 1;
        {
            let mut ctx = self.ctx();
            if !*running {
                if goal.can_use(&mut ctx) {
                    goal.start(&mut ctx);
                    *running = true;
                }
            } else if goal.can_continue_to_use(&mut ctx) {
                goal.tick(&mut ctx);
            } else {
                goal.stop(&mut ctx);
                *running = false;
            }
        }
        // `Mob`: navigation, then move/look/jump controls.
        let nav_done = self.ai.navigation.is_done();
        self.ai
            .navigation
            .tick(&self.world, &mut self.mob, &mut self.ai.controls);
        let nav_done = nav_done && self.ai.navigation.is_done();
        self.ai
            .controls
            .tick(&self.world, &mut self.mob, nav_done, &mut self.rng);
        self.living_tick();
        std::mem::take(&mut self.actions)
    }

    /// `LivingEntity.tick` parts the AI depends on: using-item counter + travel.
    fn living_tick(&mut self) {
        if self.mob.is_using_item {
            self.mob.use_item_ticks += 1;
        }
        self.travel();
    }

    /// `LivingEntity.travel` ground branch, reduced to: accumulate the input
    /// vector scaled by the friction-influenced speed, move, then apply
    /// friction. Entity collision blocks the move (mobs cannot walk through
    /// players), matching the vanilla entity push-out.
    fn travel(&mut self) {
        const FRICTION: f64 = 0.6 * 0.91; // stone slipperiness * 0.91 (`LivingEntity.travel`)
        let input = Vec3::new(self.mob.xxa as f64, self.mob.yya as f64, self.mob.zza as f64);
        let len_sqr = input.x * input.x + input.y * input.y + input.z * input.z;
        let mut delta = self.delta;
        if len_sqr >= 1.0e-7 {
            let mut scaled = input;
            if len_sqr > 1.0 {
                let len = len_sqr.sqrt();
                scaled = Vec3::new(input.x / len, input.y / len, input.z / len);
            }
            // `LivingEntity.getFrictionInfluencedSpeed` on the ground.
            let speed = self.mob.speed as f64 * (0.216 / (FRICTION * FRICTION * FRICTION));
            let sin = (self.mob.y_rot * crate::mth::DEG_TO_RAD).sin() as f64;
            let cos = (self.mob.y_rot * crate::mth::DEG_TO_RAD).cos() as f64;
            let dx = scaled.x * speed * cos - scaled.z * speed * sin;
            let dz = scaled.z * speed * cos + scaled.x * speed * sin;
            delta = Vec3::new(delta.x + dx, 0.0, delta.z + dz);
        }

        let new_pos = Vec3::new(self.mob.pos.x + delta.x, self.mob.pos.y, self.mob.pos.z + delta.z);
        if self.blocked(new_pos) {
            self.delta = Vec3::ZERO;
        } else {
            self.mob.pos = new_pos;
            self.delta = Vec3::new(delta.x * FRICTION, 0.0, delta.z * FRICTION);
        }
    }

    fn blocked(&self, pos: Vec3) -> bool {
        let hw = self.mob.bb_width as f64 * 0.5;
        let box_ = Aabb::new(
            pos.x - hw,
            pos.y,
            pos.z - hw,
            pos.x + hw,
            pos.y + self.mob.bb_height as f64,
            pos.z + hw,
        );
        self.world
            .entities
            .iter()
            .any(|e| box_.intersects(&entity_box(e)))
    }
}

/// Zombie: `ZombieAttackGoal` + `NearestAttackableTargetGoal` against a player
/// 10 blocks away. The mob targets it, walks the path, and lands hits every 20
/// ticks (`MeleeAttackGoal.ticksUntilNextAttack`).
#[test]
fn zombie_melee_targets_walks_and_attacks_at_vanilla_interval() {
    let mut world = GridWorld::new();
    world.stone_floor(-16, -16, 32, 16, 63);
    world.entities.push(player_at(10.5, 64.0, 0.5, 100));

    let mut h = Harness::new(world, grounded_mob(0.5, 0.5, 63, "minecraft:zombie"));
    h.ai.navigation = PathNavigation::ground(16.0);
    h.ai.targets.add_goal(
        2,
        Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)),
    );
    h.ai.goals.add_goal(3, Box::new(ZombieAttackGoal::new(1.0, false)));

    let mut targeted = false;
    let mut attack_ticks: Vec<usize> = Vec::new();
    let mut x_at_100 = None;
    for tick in 0..400 {
        let actions = h.step();
        if h.mob.target.as_ref().map(|t| t.id) == Some(100) {
            targeted = true;
        }
        if tick == 100 {
            x_at_100 = Some(h.mob.pos.x);
        }
        for a in &actions {
            if let AiAction::MeleeAttack { target } = a {
                assert_eq!(*target, 100);
                attack_ticks.push(tick);
            }
        }
    }

    assert!(
        targeted,
        "NearestAttackableTargetGoal targets the player — NearestAttackableTargetGoal"
    );
    assert!(
        x_at_100.expect("tick 100") > 1.5,
        "navigation advances the mob along the path — PathNavigation.tick PathNavigation"
    );
    assert!(
        !attack_ticks.is_empty(),
        "MeleeAttackGoal emits MeleeAttack inside DEFAULT_ATTACK_REACH — MeleeAttackGoal"
    );
    assert!(
        attack_ticks[0] > 20,
        "MeleeAttackGoal.canUse cooldown — MeleeAttackGoal"
    );
    assert!(
        attack_ticks.len() >= 10,
        "the zombie keeps attacking while in reach, got {attack_ticks:?}"
    );
    // A nav path timeout (`PathNavigation.timeoutPath` — `PathNavigation`)
    // later drops the path and restarts the goal, which resets the cooldown —
    // vanilla behavior for a mob that cannot push past its target.
    for w in attack_ticks.windows(2).take(10) {
        assert_eq!(
            w[1] - w[0],
            20,
            "MeleeAttackGoal.resetAttackCooldown — MeleeAttackGoal (adjustedTickDelay(20))"
        );
    }
}

/// `RandomStrollGoal` picks a reachable position and walks there.
#[test]
fn random_stroll_picks_position_and_walks_there() {
    let mut world = GridWorld::new();
    world.stone_floor(-16, -16, 16, 16, 63);

    let mut h = Harness::new(world, grounded_mob(0.5, 0.5, 63, "minecraft:zombie"));
    h.ai.navigation = PathNavigation::ground(16.0);
    let mut goal = RandomStrollGoal::new(0.6, RandomStrollGoal::DEFAULT_INTERVAL, true);
    goal.trigger();

    let mut running = false;
    let mut target = None;
    let mut start_distance = None;
    for _ in 0..600 {
        h.step_goal(&mut goal, &mut running);
        if target.is_none() {
            if let Some(pos) = h.ai.navigation.target_pos {
                target = Some(pos);
                start_distance = Some(distance(h.mob.pos, pos));
            }
        }
        if h.ai.navigation.is_done() && target.is_some() {
            break;
        }
    }

    let target = target.expect("RandomStrollGoal picks a position — RandomStrollGoal");
    assert!(
        !h.ai.navigation.is_in_progress(),
        "the mob walks the whole path — PathNavigation.moveTo PathNavigation"
    );
    let end_distance = distance(h.mob.pos, target);
    let start_distance = start_distance.expect("start distance");
    assert!(
        end_distance <= 2.0 && end_distance < start_distance - 3.0,
        "walked to the strolled position (start {start_distance}, end {end_distance}) — \
         RandomStrollGoal.start RandomStrollGoal"
    );
}

/// `RangedBowAttackGoal` pulls for 20 ticks (`getTicksUsingItem() >= 20`) and
/// then fires; the gap between shots is `attackIntervalMin + 20`
/// (`--attackTime <= 0` then the 20-tick pull) — `RangedBowAttackGoal`.
#[test]
fn ranged_bow_fires_at_vanilla_interval() {
    // Gap = attackIntervalMin (the `--attackTime <= 0` countdown) + 20 (the
    // `getTicksUsingItem() >= 20` pull) — `RangedBowAttackGoal`.
    for (attack_interval_min, expected_gap) in [(20usize, 40usize), (40, 60)] {
        let mut world = GridWorld::new();
        world.stone_floor(-16, -16, 16, 16, 63);
        world.entities.push(player_at(8.5, 64.0, 0.5, 100));

        let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:skeleton");
        mob.main_hand = Item::from_name("minecraft:bow").expect("bow item");
        let mut h = Harness::new(world, mob);
        h.ai.navigation = PathNavigation::ground(16.0);
        h.ai.targets.add_goal(
            2,
            Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)),
        );
        h.ai.goals.add_goal(
            4,
            Box::new(RangedBowAttackGoal::new(1.0, attack_interval_min as i32, 15.0)),
        );

        let mut fire_ticks: Vec<usize> = Vec::new();
        for tick in 0..400 {
            for a in h.step() {
                if let AiAction::ShootArrow { target, power } = a {
                    assert_eq!(target, 100);
                    assert!(
                        (power - 1.0).abs() < 1.0e-6,
                        "BowItem.getPowerForTime(20) == 1.0 — BowItem"
                    );
                    fire_ticks.push(tick);
                }
            }
        }

        assert!(
            fire_ticks.len() >= 3,
            "attackIntervalMin {attack_interval_min}: expected several shots, got {fire_ticks:?}"
        );
        for w in fire_ticks.windows(2) {
            assert_eq!(
                w[1] - w[0],
                expected_gap,
                "attackIntervalMin {attack_interval_min}: shoot interval — RangedBowAttackGoal"
            );
        }
    }
}

/// `RangedBowAttackGoal.tick` range gate (`RangedBowAttackGoal`): `!(targetDistSqr > attackRadiusSqr)`
/// compares the double squared distance with the float radius in double precision. A player 15.0000001 blocks away
/// is outside the 15-block range, so the goal keeps walking and `strafingTime` stays -1; a player exactly 15 blocks
/// away is inside it and starts strafing (`strafingTime` 0). Narrowing the distance to f32 first rounds 225.000003
/// onto the radius and would start strafing at 15.0000001 too. Verified against vanilla by the `mob_combat` harness
/// (`tools/parity/test_mob_combat_parity.py`, bow cases at the 15-block boundary).
#[test]
fn ranged_bow_range_gate_compares_squared_distance_in_double() {
    for (distance, in_range) in [(15.0_f64, true), (15.0000001_f64, false)] {
        let mut world = GridWorld::new();
        world.stone_floor(-16, -16, 16, 16, 63);
        world.entities.push(player_at(0.5 + distance, 64.0, 0.5, 100));

        let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:skeleton");
        mob.main_hand = Item::from_name("minecraft:bow").expect("bow item");
        mob.target = Some(player_at(0.5 + distance, 64.0, 0.5, 100));
        let mut h = Harness::new(world, mob);
        h.ai.navigation = PathNavigation::ground(16.0);

        // A seeTime of 20 (the bow has seen the target for a second) makes the range gate decide the branch.
        let mut goal = RangedBowAttackGoal::new(1.0, 20, 15.0);
        goal.seed_parity_state(20, -1, -1, false, false);
        let mut running = false;
        // The first step starts the goal (canUse), the second ticks it.
        h.step_goal(&mut goal, &mut running);
        h.step_goal(&mut goal, &mut running);

        let (_, _, strafing_time, _, _) = goal.parity_state();
        let expected = if in_range { 0 } else { -1 };
        assert_eq!(
            strafing_time, expected,
            "distance {distance}: strafingTime after one tick (RangedBowAttackGoal)"
        );
    }
}

/// `FleeSunGoal`: a burning mob in the open walks under a roof.
#[test]
fn flee_sun_moves_to_shade() {
    let mut world = GridWorld::new();
    world.stone_floor(-16, -16, 16, 16, 63);
    // Roof at y=66 over x >= 1: the mob's own column stays open to the sky
    // (`Level.canSeeSky` heightmap).
    for x in 1..=10 {
        for z in -10..=10 {
            world.set(x, 66, z, "minecraft:stone");
        }
    }
    // `Monster.getWalkTargetValue` — dark, roofed floor positions score < 0.
    for x in 1..=10 {
        for z in -10..=10 {
            world.set_walk_value(x, 64, z, -1.0);
        }
    }

    let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:skeleton");
    mob.is_on_fire = true;
    mob.is_bright_outside = true;
    assert!(
        world.can_see_sky(mob.block_position()),
        "the mob starts in the open — FleeSunGoal.canUse FleeSunGoal"
    );

    let mut h = Harness::new(world, mob);
    h.ai.navigation = PathNavigation::ground(16.0);
    let mut goal = FleeSunGoal::new(1.0);

    let mut running = false;
    let mut shade_target = None;
    for _ in 0..600 {
        h.step_goal(&mut goal, &mut running);
        if shade_target.is_none() {
            if let Some(pos) = h.ai.navigation.target_pos {
                assert!(
                    !h.world.can_see_sky(pos),
                    "the hide position is out of the sky — FleeSunGoal.getHidePos FleeSunGoal"
                );
                shade_target = Some(pos);
            }
        }
        if h.mob.pos.x > 1.0 {
            break;
        }
    }

    assert!(
        shade_target.is_some(),
        "FleeSunGoal.setWantedPos — FleeSunGoal"
    );
    assert!(
        !h.world.can_see_sky(h.mob.block_position()),
        "the mob reached the shade (x={}) — FleeSunGoal.start FleeSunGoal",
        h.mob.pos.x
    );
}

fn distance(from: Vec3, to: mc_data::math::BlockPos) -> f64 {
    let dx = from.x - (to.x as f64 + 0.5);
    let dz = from.z - (to.z as f64 + 0.5);
    (dx * dx + dz * dz).sqrt()
}

/// `HurtByTargetGoal`: the hurt mob retargets its attacker and, with
/// `setAlertOthers`, queues the same-type alert scan
/// (`HurtByTargetGoal`).
#[test]
fn hurt_by_target_sets_target_and_alerts_others() {
    let world = GridWorld::new();
    let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:zombie");
    mob.last_hurt_by_mob = Some(player_at(4.5, 64.0, 0.5, 100));
    mob.last_hurt_by_mob_timestamp = 5;

    let mut h = Harness::new(world, mob);
    let mut goal = HurtByTargetGoal::new(Vec::new()).set_alert_others(None);
    let mut running = false;
    let actions = h.step_goal(&mut goal, &mut running);

    assert!(running, "HurtByTargetGoal.canUse — HurtByTargetGoal");
    assert_eq!(
        h.mob.target.map(|t| t.id),
        Some(100),
        "HurtByTargetGoal.start sets the attacker as target — HurtByTargetGoal"
    );
    assert!(
        actions.contains(&AiAction::SetTarget(Some(100))),
        "deferred target write-back, got {actions:?}"
    );
    assert!(
        actions.contains(&AiAction::AlertOthers {
            target: 100,
            radius: (16.0, 10.0),
            ignore: None,
            recipients: AlertRecipients::Any,
        }),
        "HurtByTargetGoal.alertOthers radius = (followRange, 10) — HurtByTargetGoal, got {actions:?}"
    );
}

/// `HurtByTargetGoal.setAlertOthers(Class)`: the excluded type reaches the
/// `AlertOthers` action (`HurtByTargetGoal`, `76-111`).
#[test]
fn hurt_by_target_alert_carries_ignore_class() {
    let world = GridWorld::new();
    let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:zombie");
    mob.last_hurt_by_mob = Some(player_at(4.5, 64.0, 0.5, 100));
    mob.last_hurt_by_mob_timestamp = 5;

    let mut h = Harness::new(world, mob);
    let mut goal = HurtByTargetGoal::new(Vec::new()).set_alert_others(Some(7));
    let mut running = false;
    let actions = h.step_goal(&mut goal, &mut running);

    assert!(
        actions.contains(&AiAction::AlertOthers {
            target: 100,
            radius: (16.0, 10.0),
            ignore: Some(7),
            recipients: AlertRecipients::Any,
        }),
        "toIgnoreAlert reaches the action — HurtByTargetGoal, got {actions:?}"
    );
}

/// `PolarBear.PolarBearHurtByTargetGoal.start` (`PolarBear`): a baby bear
/// queues the adult-only alert, then stops at once, which clears its target.
#[test]
fn polar_bear_baby_alerts_adults_then_drops_target() {
    let world = GridWorld::new();
    let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:polar_bear");
    mob.is_baby = true;
    mob.last_hurt_by_mob = Some(player_at(4.5, 64.0, 0.5, 100));
    mob.last_hurt_by_mob_timestamp = 5;

    let mut h = Harness::new(world, mob);
    let mut goal = PolarBearHurtByTargetGoal::new();
    let mut running = false;
    let actions = h.step_goal(&mut goal, &mut running);

    assert!(
        actions.contains(&AiAction::AlertOthers {
            target: 100,
            radius: (16.0, 10.0),
            ignore: None,
            recipients: AlertRecipients::Adults,
        }),
        "baby branch alerts adult bears — PolarBear, got {actions:?}"
    );
    assert!(
        h.mob.target.is_none(),
        "this.stop() clears the target — PolarBear, TargetGoal"
    );
}

/// An adult polar bear has no `setAlertOthers`, so its hurt-by start queues no alert
/// (`PolarBear`, `HurtByTargetGoal`).
#[test]
fn polar_bear_adult_hurt_by_does_not_alert() {
    let world = GridWorld::new();
    let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:polar_bear");
    mob.last_hurt_by_mob = Some(player_at(4.5, 64.0, 0.5, 100));
    mob.last_hurt_by_mob_timestamp = 5;

    let mut h = Harness::new(world, mob);
    let mut goal = PolarBearHurtByTargetGoal::new();
    let mut running = false;
    let actions = h.step_goal(&mut goal, &mut running);

    assert_eq!(h.mob.target.map(|t| t.id), Some(100));
    assert!(
        !actions.iter().any(|a| matches!(a, AiAction::AlertOthers { .. })),
        "adult bear does not alert, got {actions:?}"
    );
}

/// `Ravager.hasLineOfSight` (`Ravager`): a stunned or roaring Ravager
/// sees nothing, so a `mustSee` player scan (`NearestAttackableTargetGoal`) never
/// picks a target. The clear-sight run is the control that the same setup does
/// acquire the player.
#[test]
fn ravager_stunned_or_roaring_has_no_line_of_sight() {
    let run = |line_of_sight_blocked: bool| {
        let mut world = GridWorld::new();
        world.stone_floor(-16, -16, 32, 16, 63);
        world.entities.push(player_at(6.5, 64.0, 0.5, 100));
        let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:ravager");
        mob.line_of_sight_blocked = line_of_sight_blocked;
        let mut h = Harness::new(world, mob);
        let mut goal = NearestAttackableTargetGoal::new(TargetKind::Player, true);
        let mut any_use = false;
        for _ in 0..200 {
            let mut ctx = h.ctx();
            if goal.can_use(&mut ctx) {
                any_use = true;
                break;
            }
        }
        any_use
    };
    assert!(run(false), "clear sight: the mustSee player scan picks the player (control)");
    assert!(!run(true), "stunned or roaring Ravager sees nothing — Ravager");
}

/// `RangedAttackGoal` (drowned trident: `new RangedAttackGoal(this, 1.0, 40, 10.0F)`
/// — `Drowned`): the mob stops at `attackRadius` and fires on the
/// vanilla interval `floor(lerp(dist/radius, min, max))` —
/// `RangedAttackGoal`.
#[test]
fn ranged_attack_goal_fires_on_vanilla_interval() {
    let mut world = GridWorld::new();
    world.stone_floor(-16, -16, 16, 16, 63);
    world.entities.push(player_at(6.5, 64.0, 0.5, 100));

    let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:drowned");
    mob.main_hand = Item::from_name("minecraft:trident").expect("trident item");
    let mut h = Harness::new(world, mob);
    h.ai.navigation = PathNavigation::ground(16.0);
    h.ai.targets.add_goal(
        2,
        Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)),
    );
    // attackIntervalMin == attackIntervalMax == 40 -> a constant 40-tick cadence.
    h.ai.goals
        .add_goal(2, Box::new(RangedAttackGoal::new(RangedKind::Trident, 1.0, 40, 10.0)));

    let mut fire_ticks: Vec<usize> = Vec::new();
    for tick in 0..300 {
        for a in h.step() {
            if let AiAction::ThrowTrident { target } = a {
                assert_eq!(target, 100);
                fire_ticks.push(tick);
            }
        }
    }

    assert!(
        fire_ticks.len() >= 4,
        "expected several trident throws, got {fire_ticks:?}"
    );
    for w in fire_ticks.windows(2) {
        assert_eq!(
            w[1] - w[0],
            40,
            "RangedAttackGoal interval — RangedAttackGoal, got {fire_ticks:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Raider door goals (`AbstractIllager.RaiderOpenDoorGoal`,
// `Vindicator.VindicatorBreakDoorGoal`)
// ---------------------------------------------------------------------------

/// A flat floor with a closed oak door at x = 2, both halves placed like
/// `/setblock` would (`DoorBlock.HALF`).
fn door_corridor() -> GridWorld {
    let mut w = GridWorld::new();
    w.stone_floor(-2, -2, 8, 2, 0);
    for (half, y) in [("lower", 1), ("upper", 2)] {
        w.set_props(
            2,
            y,
            0,
            "minecraft:oak_door",
            &[
                ("facing", "east"),
                ("half", half),
                ("hinge", "left"),
                ("open", "false"),
                ("powered", "false"),
            ],
        );
    }
    w
}

/// A vindicator-shaped mob standing one block west of the door, touching it
/// (`Entity.horizontalCollision`, `DoorInteractGoal`), with a live
/// path whose next nodes run through the door block
/// (`DoorInteractGoal`).
fn vindicator_at_door(world: &GridWorld) -> (PathMob, PathNavigation) {
    let mut mob = grounded_mob(1.5, 0.5, 0, "minecraft:vindicator");
    mob.bb_width = 0.6;
    mob.bb_height = 1.95;
    mob.horizontal_collision = true;
    let mut nav = PathNavigation::ground(16.0);
    // `Vindicator.finalizeSpawn`'s `setCanOpenDoors(true)`
    // (`Vindicator`).
    nav.set_can_open_doors(true);
    nav.move_to_xyz(world, &mob, 4.5, 1.0, 0.5, 1.0);
    assert!(!nav.is_done(), "the corridor has a live path");
    (mob, nav)
}

/// `RaiderOpenDoorGoal` opens the door only while the raider has an active
/// raid: `super.canUse() && AbstractIllager.this.hasActiveRaid()`
/// (`AbstractIllager`).
#[test]
fn raider_open_door_goal_needs_an_active_raid() {
    use crate::goals::RaiderOpenDoorGoal;

    for (raid_active, expect_open) in [(false, false), (true, true)] {
        let world = door_corridor();
        let (mob, nav) = vindicator_at_door(&world);
        let mut h = Harness::new(world, mob);
        h.mob.raid_active = raid_active;
        h.ai.navigation = nav;

        let mut goal = RaiderOpenDoorGoal::new();
        let mut ctx = h.ctx();
        assert_eq!(
            goal.can_use(&mut ctx),
            expect_open,
            "raid_active={raid_active}: RaiderOpenDoorGoal.canUse"
        );
        if expect_open {
            goal.start(&mut ctx);
            assert!(
                ctx.actions.iter().any(|a| matches!(
                    a,
                    AiAction::SetDoorOpen { pos, open: true } if *pos == mc_data::math::BlockPos::new(2, 2, 0)
                )),
                "OpenDoorGoal.start opens the door (OpenDoorGoal), got {:?}",
                ctx.actions
            );
        } else {
            assert!(ctx.actions.is_empty(), "no door write without a raid");
        }
    }
}

/// `OpenDoorGoal.start` does not call `DoorInteractGoal.start` (`OpenDoorGoal`), so the pass-through flag is
/// never set: a mob that walks past the door keeps an `OpenDoorGoal(closeDoor = true)` running (`canContinueToUse`,
/// `OpenDoorGoal`) until the 20-tick timeout. Vanilla's raider goal uses `closeDoor = false`, so this is the
/// class's own behaviour, not the raider's. A captured direction would close the door on the crossing
/// (`DoorInteractGoal.tick`, `DoorInteractGoal`).
#[test]
fn open_door_goal_does_not_close_on_the_pass_through() {
    use crate::goals::OpenDoorGoal;
    let world = door_corridor();
    let (mob, nav) = vindicator_at_door(&world);
    let mut h = Harness::new(world, mob);
    h.ai.navigation = nav;
    let mut goal = OpenDoorGoal::new(true);
    {
        let mut ctx = h.ctx();
        assert!(goal.can_use(&mut ctx), "the mob can use the door");
        goal.start(&mut ctx);
    }
    // The door's centre is at x = 2.5; the mob walks east through it.
    h.mob.pos.x = 2.9;
    let mut ctx = h.ctx();
    goal.tick(&mut ctx);
    assert!(
        goal.can_continue_to_use(&mut ctx),
        "the pass-through does not stop the goal: only the 20-tick timeout closes the door (OpenDoorGoal)"
    );
}

/// `Mob.isWithinHome(Vec3)` (`Mob`) measures `homePosition.distToCenterSqr(pos)` (`Vec3i`),
/// which centres the home block on all three axes, so y gets the block's + 0.5 as well.
#[test]
fn home_distance_centres_the_home_block_on_y() {
    let mut mob = grounded_mob(0.0, 0.0, 0, "minecraft:zombie");
    mob.home_pos = mc_data::math::BlockPos::new(0, 10, 0);
    mob.home_radius = 2;
    // The block's centre is (0.5, 10.5, 0.5); this point is 1.5 above it: 1.5 * 1.5 = 2.25 < 4 is inside.
    assert!(mob.is_within_home_vec(mc_data::math::Vec3::new(0.5, 12.0, 0.5)), "y is measured from the block centre (Vec3i)");
}

/// `FollowPlayerRiddenEntityGoal` extends `Goal` and never calls `setFlags` (`FollowPlayerRiddenEntityGoal`), so it
/// holds no flag: the MOVE goals (the guardian's avoid goal among them) keep running beside it.
#[test]
fn follow_ridden_goal_holds_no_flag() {
    use crate::goal::{Flags, Goal};
    use crate::goals::{FollowPlayerRiddenEntityGoal, RiddenKind};
    let goal = FollowPlayerRiddenEntityGoal::new(RiddenKind::Boat);
    assert_eq!(goal.flags(), Flags::NONE, "no flag: vanilla never calls setFlags on this goal");
}

/// `VindicatorBreakDoorGoal` breaks the door on NORMAL/HARD
/// (`Vindicator.DOOR_BREAKING_PREDICATE`, `Vindicator`) after the
/// 240-tick `getDoorBreakTime` floor (`BreakDoorGoal`), and never
/// outside a raid (`Vindicator`).
#[test]
fn vindicator_break_door_goal_breaks_on_normal_and_hard_inside_a_raid() {
    use crate::goals::VindicatorBreakDoorGoal;

    for (difficulty, raid_active, expect_break) in [
        (crate::world::Difficulty::Easy, true, false),
        (crate::world::Difficulty::Normal, false, false),
        (crate::world::Difficulty::Normal, true, true),
        (crate::world::Difficulty::Hard, true, true),
    ] {
        let world = {
            let mut w = door_corridor();
            w.difficulty = difficulty;
            w
        };
        let (mob, nav) = vindicator_at_door(&world);
        let mut h = Harness::new(world, mob);
        h.mob.raid_active = raid_active;
        h.ai.navigation = nav;

        let mut goal = VindicatorBreakDoorGoal::new();
        let mut running = false;
        let mut broke_at: Option<i32> = None;
        for tick in 0..400 {
            // (`Vindicator` rolls `nextInt(reducedTickDelay(10))`,
            // i.e. one in five, so the start window is bounded, not exact.)
            let actions = h.step_goal(&mut goal, &mut running);
            if actions.iter().any(|a| matches!(
                a,
                AiAction::BreakBlock(pos) if *pos == mc_data::math::BlockPos::new(2, 2, 0)
            )) {
                broke_at = Some(tick);
                break;
            }
        }
        if expect_break {
            let tick =
                broke_at.unwrap_or_else(|| panic!("{difficulty:?}+raid: the door is never broken"));
            assert!(
                tick >= 240,
                "{difficulty:?}+raid: BreakDoorGoal waits its 240-tick break time (broke at {tick})"
            );
        } else {
            assert_eq!(
                broke_at, None,
                "{difficulty:?} raid_active={raid_active}: the door is never broken"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Iron golem village goals — `MoveBackToVillageGoal`,
// `DefendVillageTargetGoal`
// ---------------------------------------------------------------------------

/// `BehaviorUtils.findSectionClosestToVillage` (`BehaviorUtils`)
/// and the `isVillage` gate `MoveBackToVillageGoal.canUse` uses
/// (`MoveBackToVillageGoal`): the cube search walks one section
/// towards the village, and a village section itself yields "in the village".
#[test]
fn golem_move_back_finds_the_closest_village_section() {
    use crate::world::SectionPos;
    struct VillageWorld {
        village: SectionPos,
    }
    impl mc_physics::BlockGetter for VillageWorld {
        fn block_state(&self, _pos: mc_data::math::BlockPos) -> mc_data::block::BlockState {
            mc_data::block::BlockState::AIR
        }
    }
    impl MobWorld for VillageWorld {
        fn sections_to_village(&self, section: SectionPos) -> i32 {
            ((section.x - self.village.x).abs()
                + (section.y - self.village.y).abs()
                + (section.z - self.village.z).abs())
            .min(7)
        }
        fn random(&mut self) -> &mut dyn crate::random::RandomSource {
            unreachable!()
        }
    }
    let world = VillageWorld { village: SectionPos::new(0, 12, 0) };
    // Three sections out, the 2-section cube only reaches x = 1.
    assert_eq!(
        crate::goals::closest_section_to_village(&world, SectionPos::new(3, 12, 0), 2),
        SectionPos::new(1, 12, 0),
        "the cube search steps one section towards the village"
    );
    // The village section reports 0, so `canUse`'s `isVillage` bails out.
    assert_eq!(world.sections_to_village(SectionPos::new(0, 12, 0)), 0);
}

/// `DefendVillageTargetGoal` resets `potential_target` at the start of `can_use`
/// and on `stop`, so once reputation recovers or villagers leave, a previously
/// targeted player is not re-acquired from stale state.
#[test]
fn defend_village_target_goal_resets_stale_potential_target() {
    use crate::goals::DefendVillageTargetGoal;

    struct RepWorld {
        inner: GridWorld,
        rep: i32,
    }
    impl mc_physics::BlockGetter for RepWorld {
        fn block_state(&self, pos: mc_data::math::BlockPos) -> mc_data::block::BlockState {
            self.inner.block_state(pos)
        }
    }
    impl MobWorld for RepWorld {
        fn entities_in_box(&self, center: Vec3, dx: f64, dy: f64, dz: f64) -> Vec<EntityRef> {
            self.inner.entities_in_box(center, dx, dy, dz)
        }
        fn player_villager_reputation(&self, _villager: i32, _player: i32) -> i32 {
            self.rep
        }
        fn random(&mut self) -> &mut dyn crate::random::RandomSource {
            self.inner.random()
        }
    }

    let mut base = GridWorld::new();
    base.stone_floor(-16, -16, 16, 16, 63);
    let mut villager = player_at(2.5, 64.0, 0.5, 50);
    villager.is_player = false;
    villager.type_id = entity_type("minecraft:villager");
    villager.type_name = "minecraft:villager";
    let offender = player_at(3.5, 64.0, 0.5, 100);
    base.entities.push(villager);
    base.entities.push(offender);

    let mut world = RepWorld { inner: base, rep: -120 };
    let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:iron_golem");
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = crate::control::Controls::default();
    let mut actions = Vec::new();
    let mut rng = SimpleRng::new(7);
    let mut goal = DefendVillageTargetGoal::new();

    {
        let mut ctx = GoalCtx {
            mob: &mut mob,
            world: &world,
            nav: &mut nav,
            controls: &mut controls,
            actions: &mut actions,
            random: &mut rng,
            sensing: None,
        };
        assert!(goal.can_use(&mut ctx), "golem acquires offender at rep -120");
        goal.start(&mut ctx);
        assert_eq!(ctx.target().map(|t| t.id), Some(100));
        goal.stop(&mut ctx);
        assert!(ctx.target().is_none(), "stop clears mob target");
    }

    // Reputation recovers above -100: re-evaluating `can_use` must NOT stick to offender 100.
    world.rep = 0;
    {
        let mut ctx = GoalCtx {
            mob: &mut mob,
            world: &world,
            nav: &mut nav,
            controls: &mut controls,
            actions: &mut actions,
            random: &mut rng,
            sensing: None,
        };
        assert!(
            !goal.can_use(&mut ctx),
            "reputation recovered: stale potential_target must not re-trigger"
        );
    }
}

/// `TradeWithPlayerGoal.canUse` yields while the trader was hurt recently:
/// `wasHurtRecently()` is `hurtTime > 0` in 26.3 (`TradeWithPlayerGoal`,
/// `LivingEntity`). 26.2 read `hurtMarked`, which 26.3 no longer has.
#[test]
fn trade_goal_yields_while_the_trader_was_hurt_recently() {
    use crate::goals::TradeWithPlayerGoal;

    for (hurt_time, expect_trade) in [(0, true), (10, false)] {
        let mut world = GridWorld::new();
        world.stone_floor(-16, -16, 16, 16, 63);
        world.entities.push(player_at(2.5, 64.0, 0.5, 100));
        world.trading_player = Some(100);
        let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:wandering_trader");
        mob.hurt_time = hurt_time;

        let mut h = Harness::new(world, mob);
        let mut goal = TradeWithPlayerGoal::new();
        let mut running = false;
        h.step_goal(&mut goal, &mut running);
        assert_eq!(
            running, expect_trade,
            "hurt_time {hurt_time}: TradeWithPlayerGoal.canUse — TradeWithPlayerGoal"
        );
    }
}

/// `BreathAirGoal.canUse` runs only below 140 air (`BreathAirGoal`).
#[test]
fn breath_air_goal_runs_only_below_140_air() {
    use crate::goals::BreathAirGoal;

    for (air, expect_run) in [(139, true), (140, false)] {
        let mut world = GridWorld::new();
        world.stone_floor(-16, -16, 16, 16, 63);
        let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:dolphin");
        mob.air_supply = air;

        let mut h = Harness::new(world, mob);
        let mut goal = BreathAirGoal::new();
        let mut running = false;
        h.step_goal(&mut goal, &mut running);
        assert_eq!(
            running, expect_run,
            "air {air}: BreathAirGoal.canUse — BreathAirGoal"
        );
    }
}

/// `LivingEntity.stopUsingItem` clears only the using bit (`LivingEntity`),
/// so the hand of the last `startUsingItem` rides in `StopUsingItem`.
#[test]
fn stop_using_item_carries_the_hand_of_the_last_start() {
    use crate::action::Hand;

    for hand in [Hand::MainHand, Hand::OffHand] {
        let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:skeleton");
        mob.main_hand = Item::from_name("minecraft:bow").expect("bow item");
        mob.off_hand = Item::from_name("minecraft:bow").expect("bow item");
        let mut h = Harness::new(GridWorld::new(), mob);
        {
            let mut ctx = h.ctx();
            ctx.start_using_item(hand);
            ctx.stop_using_item();
        }
        assert_eq!(
            h.actions,
            vec![AiAction::StartUsingItem(hand), AiAction::StopUsingItem(hand)],
            "stop keeps the hand of the last start, got {:?}",
            h.actions
        );
    }
}

/// A raider snapshot (`Raider.class`) for the witch goals.
fn raider_at(x: f64, z: f64, id: i32, kind: &str, health: f32) -> EntityRef {
    let mut e = player_at(x, 64.0, z, id);
    e.is_player = false;
    e.type_name = match kind {
        "vindicator" => "minecraft:vindicator",
        "pillager" => "minecraft:pillager",
        "witch" => "minecraft:witch",
        "ravager" => "minecraft:ravager",
        other => panic!("unknown raider {other}"),
    };
    e.type_id = entity_type(e.type_name);
    e.health = health;
    e
}

/// `NearestHealableRaiderTargetGoal` (`NearestHealableRaiderTargetGoal`):
/// the 200-tick cooldown and `getRandom().nextBoolean()` gate the search,
/// `hasActiveRaid()` gates it again, and the target has to be a raider that
/// is not a witch (`Witch`).
#[test]
fn nearest_healable_raider_goal_targets_raiders_but_not_witches() {
    use crate::goals::NearestHealableRaiderTargetGoal;

    let mut world = GridWorld::new();
    world.stone_floor(-16, -16, 32, 16, 63);
    // A witch stands closer than the vindicators: the subselector must skip it.
    world.entities.push(raider_at(2.5, 0.5, 200, "witch", 10.0));
    world.entities.push(raider_at(6.5, 0.5, 201, "vindicator", 4.0));
    world.entities.push(raider_at(9.5, 0.5, 202, "pillager", 2.0));

    let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:witch");
    mob.raid_active = true;
    let mut h = Harness::new(world, mob);
    let mut goal = NearestHealableRaiderTargetGoal::new();
    let mut running = false;

    // Without an active raid `canUse` bails at `!((Raider)this.mob)
    // .hasActiveRaid()` (`NearestHealableRaiderTargetGoal`).
    h.mob.raid_active = false;
    let mut skipped_all = true;
    for _ in 0..200 {
        let mut ctx = h.ctx();
        if goal.can_use(&mut ctx) {
            skipped_all = false;
            break;
        }
    }
    assert!(skipped_all, "no raid -> no heal target — NearestHealableRaiderTargetGoal");

    // With the raid active the goal finds the nearest non-witch raider: the
    // vindicator at 6 blocks, never the witch at 2 (`Witch`).
    h.mob.raid_active = true;
    let mut targeted = None;
    for _ in 0..500 {
        h.mob.tick_count += 1;
        {
            let mut ctx = h.ctx();
            if !running {
                if goal.can_use(&mut ctx) {
                    goal.start(&mut ctx);
                    running = true;
                }
            }
        }
        if running {
            targeted = h.mob.target.as_ref().map(|t| t.id);
            break;
        }
    }
    assert_eq!(
        targeted,
        Some(201),
        "the nearest non-witch raider (vindicator at 6 blocks) is the heal target, not the witch at 2 — Witch"
    );
    // `start` arms the cooldown at `reducedTickDelay(200)` = 100
    // (`NearestHealableRaiderTargetGoal`, `Goal`).
    assert_eq!(
        h.mob.witch_heal_cooldown,
        NearestHealableRaiderTargetGoal::DEFAULT_COOLDOWN / 2,
        "start arms cooldown = reducedTickDelay(200) — NearestHealableRaiderTargetGoal"
    );

    // While the cooldown runs, `canUse` refuses without drawing the boolean.
    let mut refused = 0;
    for _ in 0..10 {
        let mut ctx = h.ctx();
        if !goal.can_use(&mut ctx) {
            refused += 1;
        }
    }
    assert_eq!(refused, 10, "cooldown > 0 blocks the search — NearestHealableRaiderTargetGoal");
}

/// `NearestAttackableWitchTargetGoal.canUse` is
/// `this.canAttack && super.canUse()` (`NearestAttackableWitchTargetGoal`),
/// and `Witch.aiStep` (`Witch`) sets that flag from the heal
/// cooldown's expiry.
#[test]
fn nearest_attackable_witch_goal_gated_by_can_attack() {
    use crate::goals::NearestAttackableWitchTargetGoal;

    let mut world = GridWorld::new();
    world.stone_floor(-16, -16, 32, 16, 63);
    world.entities.push(player_at(6.5, 64.0, 0.5, 100));

    let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:witch");
    mob.witch_can_attack_players = false;
    let mut h = Harness::new(world, mob);
    let mut goal = NearestAttackableWitchTargetGoal::new(TargetKind::Player, 10, true, false);

    let mut any_use = false;
    for _ in 0..200 {
        let mut ctx = h.ctx();
        if goal.can_use(&mut ctx) {
            any_use = true;
            break;
        }
    }
    assert!(
        !any_use,
        "canAttack = false blocks the player search — NearestAttackableWitchTargetGoal"
    );

    h.mob.witch_can_attack_players = true;
    let mut targeted = false;
    for _ in 0..200 {
        let mut ctx = h.ctx();
        if goal.can_use(&mut ctx) {
            goal.start(&mut ctx);
            targeted = h.mob.target.as_ref().map(|t| t.id) == Some(100);
            break;
        }
    }
    assert!(
        targeted,
        "canAttack = true restores the player target — Witch"
    );
}

/// `Witch.performRangedAttack`'s target branch is `instanceof Raider`
/// (`Witch`) — the whole `#minecraft:raiders` family, not just
/// witches. The kind split drives the potion choice; this locks the family
/// predicate the server reads.
#[test]
fn raider_family_predicate_covers_every_raider_subclass() {
    for kind in ["vindicator", "pillager", "evoker", "illusioner", "witch", "ravager"] {
        assert!(
            crate::goals::is_raider_type(&format!("minecraft:{kind}")),
            "{kind} is a Raider — Raider"
        );
    }
    for kind in ["zombie", "villager", "iron_golem", "player"] {
        assert!(
            !crate::goals::is_raider_type(&format!("minecraft:{kind}")),
            "{kind} is not a Raider"
        );
    }
}

// ---------------------------------------------------------------------------
// YieldJobSite.canReachPos — `YieldJobSite`
// ---------------------------------------------------------------------------

/// `YieldJobSite.canReachPos` (`YieldJobSite`) is
/// `navigation.createPath(poiPos, type.validRange())` followed by
/// `path.canReach()`. On open flat ground with the POI's own cell free, the
/// path reaches; with a solid wall of stone boxing the destination in, it does
/// not — which is the only thing that decides whether the claim is handed over.
#[test]
fn yield_can_reach_pos_follows_the_navigation_probe() {
    let mut world = GridWorld::new();
    world.stone_floor(-16, -16, 32, 16, 63);
    let mob = grounded_mob(0.5, 0.5, 63, "minecraft:villager");
    let mut nav = PathNavigation::ground(16.0);

    // A lectern-like POI cell three blocks away, with the walkable ground
    // around it: `createPath` finds a route and `canReach` is true.
    let dest = mc_data::math::BlockPos::new(4, 64, 0);
    let path = nav.create_path(&world, &mob, dest, 1);
    assert!(path.is_some(), "a route exists on open ground");
    assert!(
        path.unwrap().can_reach(),
        "the route reaches the POI cell (YieldJobSite.canReachPos)"
    );

    // Wall the destination in completely: the probe must fail.
    for dz in -1..=1 {
        world.set(3, 64, dz, "minecraft:stone");
        world.set(5, 64, dz, "minecraft:stone");
    }
    for dx in 3..=5 {
        for dz in -1..=1 {
            world.set(dx, 65, dz, "minecraft:stone");
            world.set(dx, 66, dz, "minecraft:stone");
        }
    }
    let mut nav2 = PathNavigation::ground(16.0);
    let blocked = nav2.create_path(&world, &mob, dest, 1);
    assert!(
        blocked.map(|p| !p.can_reach()).unwrap_or(true),
        "a boxed-in POI gives no reachable path"
    );
}

// ---------------------------------------------------------------------------
// BlazeAttackGoal burst cadence — `Blaze`
// ---------------------------------------------------------------------------

/// The blaze's volley is a five-step cadence (`Blaze`): step 1
/// charges for 60 ticks, steps 2–4 each fire after 6 ticks, step 5 resets and
/// waits 100. That is three shots per burst, 6 ticks apart, then a 100-tick
/// pause before the next charge.
#[test]
fn the_blaze_fires_three_burst_shots_six_ticks_apart() {
    let mut world = GridWorld::new();
    world.stone_floor(-16, -16, 32, 16, 63);
    world.entities.push(player_at(8.5, 64.0, 0.5, 100));
    let mut h = Harness::new(world, grounded_mob(0.5, 0.5, 63, "minecraft:blaze"));
    h.ai.navigation = PathNavigation::ground(16.0);
    h.ai.targets.add_goal(
        1,
        Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)),
    );
    h.ai.goals.add_goal(4, Box::new(crate::goals::BlazeAttackGoal::new()));

    let mut shots: Vec<usize> = Vec::new();
    let mut charged_events: Vec<(usize, bool)> = Vec::new();
    for tick in 0..400 {
        let actions = h.step();
        for a in &actions {
            match a {
                AiAction::ShootSmallFireball { .. } => shots.push(tick),
                AiAction::BlazeCharged(v) => charged_events.push((tick, *v)),
                _ => {}
            }
        }
    }
    assert!(
        shots.len() >= 3,
        "the blaze fires its burst (saw {} shots in 400 ticks: {:?})",
        shots.len(),
        shots
    );
    // The three shots of one burst are 6 ticks apart, and the fourth
    // action is the next burst a full 60 + 3*6 + 100 cadence later.
    let gaps: Vec<usize> = shots.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(
        gaps.iter().take(2).all(|g| *g == 6),
        "burst shots are 6 ticks apart (gaps {gaps:?})"
    );
    assert!(
        gaps.get(2).is_some_and(|g| *g > 100),
        "the next burst waits out the reset (gaps {gaps:?})"
    );
    assert!(
        charged_events.first().is_some_and(|(_, v)| *v),
        "the burst opens by charging the blaze"
    );
}

/// `StrollThroughVillageGoal.canUse` (`StrollThroughVillageGoal`): at night (`!isBrightOutside`) a
/// mob whose section is a village section (`isCloseToVillage(pos, 6)`, `ServerLevel`) picks a land
/// position on its roll. In daylight, or with no village within six sections, it never does.
#[test]
fn village_stroll_runs_only_at_night_near_a_village() {
    use crate::goals::StrollThroughVillageGoal;
    use crate::world::SectionPos;

    let picks = |h: &mut Harness, g: &mut StrollThroughVillageGoal, rolls: usize| {
        let mut n = 0;
        for _ in 0..rolls {
            let mut ctx = h.ctx();
            if g.can_use(&mut ctx) {
                n += 1;
            }
        }
        n
    };
    let mut world = GridWorld::new();
    world.stone_floor(-16, -16, 16, 16, 63);
    let mob = grounded_mob(0.5, 0.5, 63, "minecraft:fox");
    let at = mob.pos;
    let section = SectionPos::of(mc_data::math::BlockPos::new(at.x.floor() as i32, at.y.floor() as i32, at.z.floor() as i32));
    world.village_sections.insert((section.x, section.y, section.z), 0);
    let mut h = Harness::new(world, mob);
    let mut g = StrollThroughVillageGoal::new(200);

    h.mob.is_bright_outside = false;
    assert!(picks(&mut h, &mut g, 2000) > 0, "at night, inside a village section, the stroll picks a position");

    h.mob.is_bright_outside = true;
    assert_eq!(picks(&mut h, &mut g, 2000), 0, "a bright sky refuses the stroll");

    h.mob.is_bright_outside = false;
    h.world.village_sections.clear();
    assert_eq!(picks(&mut h, &mut g, 2000), 0, "no village within six sections refuses it (`ServerLevel`)");
}

/// `BreakDoorGoal.canContinueToUse` (`BreakDoorGoal`): `doorPos.closerToCenterThan(mob.position(), 2.0)`, measured
/// from the door block's centre (`Vec3i.distToCenterSqr`, `Vec3i`), not its bottom centre.
#[test]
fn break_door_continues_only_within_two_blocks_of_the_door_block_centre() {
    use crate::goals::{BreakDoorGoal, ValidDifficulties};
    let world = {
        let mut w = door_corridor();
        w.difficulty = crate::world::Difficulty::Normal;
        w
    };
    let (mob, nav) = vindicator_at_door(&world);
    let mut h = Harness::new(world, mob);
    h.ai.navigation = nav;
    let mut goal = BreakDoorGoal::new(ValidDifficulties::HarderThanEasy);
    {
        let mut ctx = h.ctx();
        assert!(goal.can_use(&mut ctx), "the mob can break the door");
        goal.start(&mut ctx);
    }
    // The goal picks the door's upper block (2, 2, 0), as the vindicator test does: its centre is (2.5, 2.5, 0.5), and the
    // feet at y = 1.0 are 1.5 below it. dist² = 2.25 + dz²: dz 1.0 gives 3.25 (< 4); dz 1.4 gives 4.21 (vanilla refuses).
    // The bottom centre (2.5, 2.0, 0.5) would give 2.96 for dz 1.4, so it would wrongly continue.
    h.mob.pos = mc_data::math::Vec3::new(2.5, 1.0, 0.5 + 1.0);
    assert!(goal.can_continue_to_use(&mut h.ctx()), "inside two blocks of the door's centre");
    h.mob.pos = mc_data::math::Vec3::new(2.5, 1.0, 0.5 + 1.4);
    assert!(
        !goal.can_continue_to_use(&mut h.ctx()),
        "1.4 blocks away from the door block's centre is outside 2.0 (BreakDoorGoal)"
    );
}

/// H6: `Mob` owns the cadence, not `GoalSelector.tick`.
/// Pending goals draw in insertion order only on full passes; the target
/// goal's default interval is `reducedTickDelay(10)`.
#[test]
fn h6_selector_preserves_cadence_and_rng_draw_order() {
    use std::sync::{Arc, Mutex};
    use crate::goal::{Flags, GoalSelector};
    use crate::random::RandomSource;

    struct TraceRng(Vec<i32>);
    impl RandomSource for TraceRng {
        fn next_int(&mut self, bound: i32) -> i32 {
            self.0.push(bound);
            bound - 1
        }
        fn next_float(&mut self) -> f32 {
            panic!("selectors must not add RNG draws");
        }
    }
    struct Pending;
    impl Goal for Pending {
        fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
            ctx.random.next_int(13);
            false
        }
    }
    struct Running {
        every_tick: bool,
        calls: Arc<Mutex<Vec<(i32, &'static str)>>>,
    }
    impl Goal for Running {
        fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
            self.calls.lock().unwrap().push((ctx.mob.tick_count, "start"));
            true
        }
        fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
            self.calls.lock().unwrap().push((ctx.mob.tick_count, "continue"));
            true
        }
        fn requires_update_every_tick(&self) -> bool {
            self.every_tick
        }
        fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
            self.calls.lock().unwrap().push((ctx.mob.tick_count, "tick"));
        }
        fn flags(&self) -> Flags {
            Flags::NONE
        }
    }
    for entity_id in [0, 1] {
        let mut selector = GoalSelector::new();
        selector.add_goal(1, Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, false)));
        selector.add_goal(2, Box::new(Pending));
        let normal = Arc::new(Mutex::new(Vec::new()));
        let every = Arc::new(Mutex::new(Vec::new()));
        selector.add_goal(3, Box::new(Running { every_tick: false, calls: normal.clone() }));
        selector.add_goal(4, Box::new(Running { every_tick: true, calls: every.clone() }));
        let world = GridWorld::new();
        let mut mob = PathMob::default();
        let mut nav = PathNavigation::ground(16.0);
        let mut controls = crate::control::Controls::default();
        let mut actions = Vec::new();
        let mut rng = TraceRng(Vec::new());
        let mut expected_normal = Vec::new();
        let mut expected_every = Vec::new();
        for tick in 0..10 {
            mob.tick_count = tick;
            let full = tick <= 1 || (tick + entity_id) % 2 == 0;
            let before = rng.0.len();
            let mut ctx = GoalCtx {
                mob: &mut mob, world: &world, nav: &mut nav,
                controls: &mut controls, actions: &mut actions, random: &mut rng,
                sensing: None,
            };
            selector.server_ai_step(tick, entity_id, &mut ctx);
            assert_eq!(&rng.0[before..], if full { &[5, 13][..] } else { &[][..] });
            if full {
                let phase = if tick == 0 { "start" } else { "continue" };
                expected_normal.extend([(tick, phase), (tick, "tick")]);
                expected_every.push((tick, phase));
            }
            expected_every.push((tick, "tick"));
        }
        assert_eq!(*normal.lock().unwrap(), expected_normal);
        assert_eq!(*every.lock().unwrap(), expected_every);
    }
}

/// H6: the local lock indices must survive public-list reordering and goal
/// removal. A replaced goal's other flags stay locked until next cleanup
/// (`GoalSelector`), even though that goal has stopped.
#[test]
fn h6_selector_lock_indices_preserve_replacement_and_cleanup() {
    use crate::goal::{Flag, Flags, GoalSelector, TestGoal};
    let mut selector = GoalSelector::new();
    let low = selector.add_goal(4, Box::new(TestGoal::new(Flags::new(&[Flag::Move, Flag::Look]))));
    let look = selector.add_goal(5, Box::new(TestGoal::new(Flags::LOOK)));
    let world = GridWorld::new();
    let mut mob = PathMob::default();
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = crate::control::Controls::default();
    let mut actions = Vec::new();
    let mut rng = SimpleRng::new(1);
    let mut ctx = GoalCtx {
        mob: &mut mob, world: &world, nav: &mut nav,
        controls: &mut controls, actions: &mut actions, random: &mut rng,
        sensing: None,
    };
    selector.tick(&mut ctx);
    assert!(selector.is_running(low));
    assert!(!selector.is_running(look));
    selector.available.reverse();
    let high = selector.add_goal(3, Box::new(TestGoal::new(Flags::MOVE)));
    selector.tick(&mut ctx);
    assert!(selector.is_running(high));
    assert!(!selector.is_running(low));
    assert!(!selector.is_running(look));
    selector.tick(&mut ctx);
    assert!(selector.is_running(look));
    selector.remove_goal_id(high, &mut ctx);
    selector.tick(&mut ctx);
    assert!(selector.is_running(low));
    assert!(!selector.is_running(look));
    selector.disable_flag(Flag::Look);
    selector.tick(&mut ctx);
    assert!(!selector.has_tasks());
}

/// H6: `ServerEntityGetter.getNearestPlayer` uses only players, first on
/// equal distance, and `TargetingConditions` owns range/visibility filtering.
#[test]
fn h6_player_search_preserves_targeting_without_entity_queries() {
    use std::cell::Cell;
    use crate::random::RandomSource;
    use crate::targeting::TargetingConditions;
    struct PlayerWorld {
        grid: GridWorld,
        queries: Cell<usize>,
    }
    impl mc_physics::BlockGetter for PlayerWorld {
        fn block_state(&self, pos: mc_data::math::BlockPos) -> mc_data::block::BlockState {
            self.grid.block_state(pos)
        }
    }
    impl MobWorld for PlayerWorld {
        fn random(&mut self) -> &mut dyn RandomSource {
            &mut self.grid.rng
        }
        fn nearby_entities(&self, _: Vec3, _: f64) -> Vec<EntityRef> {
            panic!("nearest-player goals must not query the mob index");
        }
        fn for_each_player(&self, origin: Vec3, range: f64, visit: &mut dyn FnMut(&EntityRef)) {
            self.queries.set(self.queries.get() + 1);
            self.grid.for_each_player(origin, range, visit);
        }
    }
    let wheat = Item::from_name("minecraft:wheat").unwrap();
    let mut grid = GridWorld::new();
    let mut food = player_at(8.0, 1.0, 0.0, 2);
    food.off_hand = wheat;
    let mut hidden = player_at(2.0, 1.0, 0.0, 3);
    hidden.can_be_seen_by_anyone = false;
    hidden.main_hand = wheat;
    let mut invisible = player_at(6.0, 1.0, 0.0, 4);
    invisible.visibility_percent = 0.1;
    invisible.main_hand = wheat;
    let mut far = player_at(30.0, 1.0, 0.0, 5);
    far.main_hand = wheat;
    far.visibility_percent = 3.0;
    let mut boundary = player_at(10.0, 1.0, 0.0, 6);
    boundary.main_hand = wheat;
    let tie = EntityRef { id: 9, ..food };
    let nonplayer = EntityRef { id: 8, is_player: false, ..food };
    grid.entities = vec![player_at(1.0, 1.0, 0.0, 1), food, hidden, invisible, far, boundary, tie, nonplayer];
    let world = PlayerWorld { grid, queries: Cell::new(0) };
    let mut mob = grounded_mob(0.0, 0.0, 0, "minecraft:cow");
    let mut nav = PathNavigation::ground(16.0);
    let mut controls = crate::control::Controls::default();
    let mut actions = Vec::new();
    let mut rng = SimpleRng::new(1);
    let mut ctx = GoalCtx {
        mob: &mut mob, world: &world, nav: &mut nav,
        controls: &mut controls, actions: &mut actions, random: &mut rng,
        sensing: None,
    };
    let cond = TargetingConditions::for_non_combat().ignore_line_of_sight().range(10.0);
    let has_food = |p: &EntityRef| p.main_hand == wheat || p.off_hand == wheat;
    let origin = ctx.mob.pos;
    let nearest = crate::goals::nearest_player(&ctx, &cond, origin, has_food).unwrap();
    assert_eq!(nearest.id, food.id, "offhand food; first equal-distance player wins");
    assert_eq!(crate::goals::nearest_player(&ctx, &cond, origin, |p| p.id == 6).unwrap().id, 6);
    assert_eq!(crate::goals::nearest_player(&ctx, &cond, origin, |p| p.id == 5).unwrap().id, 5,
        "visibility can exceed 1; the broad phase must not truncate its range");
    assert!(crate::goals::nearest_player(&ctx, &cond, origin, |p| p.id == 4).is_none());
    let unbounded = cond.clone().range(-1.0);
    assert_eq!(crate::goals::nearest_player(&ctx, &unbounded, origin, |p| p.id == 5).unwrap().id, 5);
    let mut tempt = crate::goals::TemptGoal::new(1.25, |i| i == Item::from_name("minecraft:wheat").unwrap(), false);
    assert!(tempt.can_use(&mut ctx));
    tempt.start(&mut ctx);
    assert!(tempt.can_continue_to_use(&mut ctx));
    tempt.stop(&mut ctx);
    let before = world.queries.get();
    for _ in 0..crate::goal::reduced_tick_delay(100) {
        assert!(!tempt.can_use(&mut ctx), "TemptGoal");
    }
    assert_eq!(world.queries.get(), before, "cooldown does not search or draw");
    assert!(tempt.can_use(&mut ctx));
}

/// `Slime.SlimeAttackGoal` sets `isDealsDamage()` (`Slime`) for the cube's move control.
/// A tiny magma cube's `canDealDamage()` has no tiny check (`MagmaCube`), so it is
/// aggressive and its jump delay divides by 3; a tiny slime is not.
#[test]
fn a_tiny_magma_cube_deals_damage_for_its_jump_delay() {
    let aggressive = |type_name: &str, size: i32, magma: bool| {
        let mut world = GridWorld::new();
        world.stone_floor(-16, -16, 16, 16, 63);
        let mut mob = grounded_mob(0.5, 0.5, 63, type_name);
        mob.slime_size = size;
        mob.slime_is_magma = magma;
        let mut h = Harness::new(world, mob);
        SlimeAttackGoal::new().tick(&mut h.ctx());
        h.mob.slime_aggressive
    };
    assert!(aggressive("minecraft:magma_cube", 1, true), "a tiny magma cube deals damage");
    assert!(!aggressive("minecraft:slime", 1, false), "a tiny slime does not deal damage");
    assert!(aggressive("minecraft:slime", 2, false), "a small slime deals damage");
}

/// `Wolf.wantsToAttack` (`Wolf`): a player the owner cannot harm (`canHarmPlayer`) is no wolf target, and a
/// player the owner can harm is one.
#[test]
fn a_wolf_targets_no_player_its_owner_cannot_harm() {
    let player = player_at(0.0, 64.0, 0.0, 9);
    assert!(!owner_target_wanted(OwnerTargetRule::Wolf, &player, 7, false));
    assert!(owner_target_wanted(OwnerTargetRule::Wolf, &player, 7, true));
}

/// `NearestAttackableTargetGoal.findTarget` (`NearestAttackableTargetGoal`) searches from the mob's eye:
/// `ServerEntityGetter.getNearestEntity` (`ServerEntityGetter`) takes the distance to `(mob.getX(),
/// mob.getEyeY(), mob.getZ())`. The player nearer the feet loses to the one nearer the eye.
#[test]
fn nearest_attackable_search_measures_from_the_mob_eye() {
    let mob = grounded_mob(0.5, 0.5, 0, "minecraft:zombie");
    let eye = mob.eye_y();
    // Feet origin: A = 2.5^2 = 6.25 < B = (eye-1)^2 + 2.9^2. Eye origin: A = 6.25 + (eye-1)^2 > B = 2.9^2.
    let mut grid = GridWorld::new();
    grid.entities = vec![player_at(3.0, 1.0, 0.5, 1), player_at(0.5, eye, 3.4, 2)];
    let mut h = Harness::new(grid, mob);
    let mut goal = NearestAttackableTargetGoal::with_interval(TargetKind::Player, 1, false, false);
    let mut ctx = h.ctx();
    assert!(goal.can_use(&mut ctx));
    goal.start(&mut ctx);
    assert_eq!(h.mob.target.as_ref().map(|t| t.id), Some(2), "the eye-nearer player is the target");
}

/// `EndermanLookForPlayerGoal` (`Enderman`) overrides canUse: `getNearestPlayer(conditions, enderman)`
/// measures from the feet (`ServerEntityGetter`) and no `nextInt(randomInterval)` is drawn first. A player who
/// stares at the enderman is the pending target on the first call, and the target only after `adjustedTickDelay(5)` = 3
/// ticks of the goal (`Enderman`). Its start sets `DATA_STARED_AT` (`Enderman`).
#[test]
fn enderman_stare_goal_searches_from_the_feet_and_counts_aggro_before_targeting() {
    let mob = grounded_mob(0.5, 0.5, 0, "minecraft:enderman");
    let mut grid = GridWorld::new();
    grid.entities = vec![player_at(0.5, 1.0, 3.5, 1)];
    grid.stared_players = vec![1];
    let mut h = Harness::new(grid, mob);
    let mut goal = NearestAttackableTargetGoal::with_interval(TargetKind::Player, 10, false, false).with_stare_or_angry();
    {
        let mut ctx = h.ctx();
        assert!(goal.can_use(&mut ctx), "the staring player is the pending target on the first call");
        goal.start(&mut ctx);
    }
    assert!(h.actions.contains(&AiAction::EndermanSetBeingStaredAt), "the start sets DATA_STARED_AT");
    assert!(h.mob.target.is_none(), "no target before the aggro countdown");
    let mut targets = Vec::new();
    for _ in 0..3 {
        let mut ctx = h.ctx();
        goal.tick(&mut ctx);
        drop(ctx);
        targets.push(h.mob.target.as_ref().map(|t| t.id));
    }
    assert_eq!(targets, vec![None, None, Some(1)], "the pending player is targeted when aggroTime runs out");
}

/// `Enderman.EndermanFreezeWhenLookedAt.canUse` (`Enderman`) asks `isBeingStaredBy(target)` of the goal's own
/// target, not of the nearest staring player. With player 1 the nearest staring player and player 2, the target, also
/// staring, the freeze runs. Before the per-target check it asked for player 1 only and stayed off.
#[test]
fn enderman_freeze_checks_the_target_not_the_nearest_staring_player() {
    let mut mob = grounded_mob(0.5, 0.5, 0, "minecraft:enderman");
    mob.target = Some(player_at(0.5, 1.0, 4.5, 2));
    let mut grid = GridWorld::new();
    grid.entities = vec![player_at(0.5, 1.0, 3.5, 1), player_at(0.5, 1.0, 4.5, 2)];
    grid.stared_players = vec![1, 2];
    let mut h = Harness::new(grid, mob);
    let mut goal = EndermanFreezeWhenLookedAt::new();
    let mut ctx = h.ctx();
    assert!(goal.can_use(&mut ctx), "the target staring at the enderman freezes it");
}

/// `Entity.getEyeY()` = `getY() + getEyeHeight()` with the type's float eye height (zombie 1.74F, `EntityTypes`).
/// The eye is that value exactly, not a ratio times the box, so eye-origin distances tie-break as vanilla's do.
#[test]
fn eye_y_is_the_entity_type_eye_height_exactly() {
    let mut mob = grounded_mob(0.5, 0.5, 0, "minecraft:zombie");
    mob.bb_height = 1.95;
    assert_eq!(mob.eye_y(), 1.0 + 1.74f32 as f64);
}

/// `Raider.HoldGroundAttackGoal.tick` (`Raider`) calls `mob.playAmbientSound()` on
/// its 1/50 roll. The action must carry `makeSound`'s voice-pitch draw to the server, not a fixed
/// pitch 1.0.
#[test]
fn raider_hold_ground_ambient_uses_the_voice_sound_action() {
    let mut mob = grounded_mob(0.5, 0.5, 0, "minecraft:pillager");
    mob.target = Some(player_at(20.0, 1.0, 0.5, 100));
    let mut h = Harness::new(GridWorld::new(), mob);
    let mut goal = HoldGroundAttackGoal::new(8.0);
    let mut fired = false;
    for _ in 0..100 {
        goal.tick(&mut h.ctx());
        if h.actions.iter().any(|action| {
            matches!(action, AiAction::MobSoundVoice { name } if *name == "minecraft:entity.pillager.ambient")
        }) {
            fired = true;
            break;
        }
        h.actions.clear();
    }
    assert!(fired, "the 1/50 patrol ambient is a makeSound at the raider's voice pitch");
}

/// `TargetGoal.canContinueToUse` (`TargetGoal`) re-reads `targetMob` when the mob's own target is
/// gone, and `Mob.canAttack` → `canBeSeenByAnyone` → `isAlive()` (`Entity`) refuses a removed one.
/// A `HurtByTargetGoal` whose attacker was unloaded with its chunk or discarded (the mob's own target already
/// cleared by `asValidTarget`) kept running on the frozen "alive" snapshot of the attacker.
#[test]
fn hurt_by_target_stops_when_its_target_mob_is_removed() {
    let mut world = GridWorld::new();
    let mut attacker = player_at(4.5, 64.0, 0.5, 100);
    attacker.is_player = false;
    attacker.type_name = "minecraft:zombie";
    attacker.type_id = entity_type("minecraft:zombie");
    world.entities.push(attacker);
    let mut mob = grounded_mob(0.5, 0.5, 63, "minecraft:zombie");
    mob.last_hurt_by_mob = Some(attacker);
    mob.last_hurt_by_mob_timestamp = 5;

    let mut h = Harness::new(world, mob);
    let mut goal = HurtByTargetGoal::new(Vec::new());
    let mut running = false;
    h.step_goal(&mut goal, &mut running);
    assert!(running, "HurtByTargetGoal.canUse starts on the live attacker");
    h.step_goal(&mut goal, &mut running);
    assert!(running, "the attacker is still there, so the goal keeps running");

    // The attacker leaves the world (chunk unload / discard): `entity_ref` cannot resolve it any more, and the
    // server has already stored `None` as the mob's own target.
    h.world.entities.clear();
    h.world.removed_entities.push(100);
    h.mob.target = None;
    h.step_goal(&mut goal, &mut running);
    assert!(!running, "TargetGoal.canContinueToUse: a removed targetMob is not alive, so the goal stops");
}
