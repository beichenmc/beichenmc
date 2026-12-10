//! `parity-probe mob_combat <resources> <cases.jsonl> <out.txt>` — the Rust side of the hostile-mob combat harness
//! (`tools/parity/java/dev/beichen/parity/VanillaMobCombatOracle.java`, driver `tools/parity/test_mob_combat_parity.py`).
//!
//! The three goals are driven with the same loop the oracle runs (`GoalSelector`: canUse/start, then
//! canContinueToUse/tick/stop per tick), and the trace of every tick is printed with floats as IEEE bits so the two
//! outputs diff byte for byte:
//! - `bow`: `RangedBowAttackGoal` (`RangedBowAttackGoal` canUse, tick), with the using-item counter of
//!   `LivingEntity.tick` between ticks;
//! - `swell`: `SwellGoal` (`SwellGoal`);
//! - `leap`: `LeapAtTargetGoal.start` (`LeapAtTargetGoal`) after a canUse that the case guarantees.
//!
//! Each tick also draws one float from the mob's own random stream, so a diverging number of draws shows up as a
//! diverging trace even when the decisions agree.

use mc_ai::action::AiAction;
use mc_ai::goal::{Goal, GoalCtx};
use mc_ai::goals::{BlazeAttackGoal, GhastShootFireballGoal, LeapAtTargetGoal, RangedBowAttackGoal};
use mc_ai::goals::SwellGoal;
use mc_ai::mob::MobAi;
use mc_ai::world::{EntityRef, GridWorld, PathMob};
use mc_data::item::Item;
use mc_data::math::Vec3;
use beichen_server::gameplay::mobs::witch::{plan_throw, ThrowTarget};
use beichen_server::gameplay::mobs::{shoot_direction, skeleton_arrow_aim, MOB_ARROW_SPAWN_EYE_OFFSET};
use beichen_server::gameplay::mobs::ghast::large_fireball_spawn;
use beichen_server::gameplay::mobs::nether::small_fireball_spawn;
use beichen_server::gameplay::mobs::enderman::{random_teleport_destination, teleport_towards_destination, TeleportDraws};
use serde_json::Value;

/// The mob's random stream: vanilla `RandomSource.create(seed)`, as the oracle seeds the mob.
struct MobRandom(mc_random::RandomSource);

impl mc_ai::RandomSource for MobRandom {
    fn next_int(&mut self, bound: i32) -> i32 {
        self.0.next_int_bound(bound)
    }
    fn next_float(&mut self) -> f32 {
        self.0.next_float()
    }
    fn next_double(&mut self) -> f64 {
        self.0.next_double()
    }
    fn next_bool(&mut self) -> bool {
        self.0.next_boolean()
    }
}

/// `LeapAtTargetGoal.canUse` draws `nextInt(reducedTickDelay(5)) == 0`; the case is built so the draw passes.
struct FirstDraw;

impl mc_ai::RandomSource for FirstDraw {
    fn next_int(&mut self, _bound: i32) -> i32 {
        0
    }
    fn next_float(&mut self) -> f32 {
        0.0
    }
}

fn entity_type(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).expect("entity type") as u16
}

fn f64_of(case: &Value, key: &str) -> Result<f64, String> {
    case.get(key).and_then(Value::as_f64).ok_or_else(|| format!("no number {key}"))
}

fn i64_of(case: &Value, key: &str) -> Result<i64, String> {
    case.get(key).and_then(Value::as_i64).ok_or_else(|| format!("no integer {key}"))
}

fn flag(case: &Value, key: &str) -> Result<bool, String> {
    case.get(key).and_then(Value::as_bool).ok_or_else(|| format!("no flag {key}"))
}

fn vec_of(case: &Value, key: &str) -> Result<Vec3, String> {
    let a = case.get(key).and_then(Value::as_array).ok_or_else(|| format!("no array {key}"))?;
    let at = |i: usize| a.get(i).and_then(Value::as_f64).ok_or_else(|| format!("no number in {key}"));
    Ok(Vec3::new(at(0)?, at(1)?, at(2)?))
}

/// The victim the oracle uses: a zombie, alive, standing at `pos` (`Zombie` target of `Mob.target`).
fn zombie_at(pos: Vec3) -> EntityRef {
    EntityRef {
        id: 3,
        pos,
        eye_y: pos.y + 1.79,
        is_player: false,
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
        type_id: entity_type("minecraft:zombie"),
        tame: None,
        type_name: "minecraft:zombie",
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
        bb_height: 1.95,
        sheep_blue: false,
        item_has_pickup_delay: false,
        item_in_water: false,
    }
}

/// A mob standing on the ground at `pos`, of the given registry type and box.
fn mob_at(pos: Vec3, type_name: &str, width: f32, height: f32) -> PathMob {
    let mut mob = PathMob::default();
    mob.pos = pos;
    mob.xo = pos.x;
    mob.zo = pos.z;
    mob.on_ground = true;
    mob.eid = 7;
    mob.type_id = entity_type(type_name);
    mob.bb_width = width;
    mob.bb_height = height;
    mob.head_item = Item::AIR;
    mob
}

/// `RangedBowAttackGoal` trace: the oracle's `bow` op.
fn bow(case: &Value) -> Result<String, String> {
    let origin = Vec3::new(0.5, 64.0, 0.5);
    let dx = f64_of(case, "dx")?;
    let dz = f64_of(case, "dz")?;
    let hard = case.get("difficulty").and_then(Value::as_str) == Some("hard");
    // AbstractSkeleton.reassessWeaponGoal (AbstractSkeleton): getHardAttackInterval (20) on Hard,
    // getAttackInterval (40) otherwise. The oracle reads the same protected values from vanilla.
    let interval = if hard { 20 } else { 40 };
    let mut mob = mob_at(origin, "minecraft:skeleton", 0.6, 1.99);
    mob.main_hand = Item::from_name("minecraft:bow").ok_or("no bow item")?;
    mob.target = Some(zombie_at(Vec3::new(origin.x + dx, origin.y, origin.z + dz)));
    let mut goal = RangedBowAttackGoal::new(1.0, interval, 15.0);
    goal.seed_parity_state(
        i64_of(case, "see")? as i32,
        i64_of(case, "attack_time")? as i32,
        i64_of(case, "strafing_time")? as i32,
        flag(case, "clockwise")?,
        flag(case, "backwards")?,
    );
    if flag(case, "using")? {
        mob.is_using_item = true;
        // LivingEntity.getTicksUsingItem: the ticks already spent pulling the bow.
        mob.use_item_ticks = i64_of(case, "use_ticks")? as i32;
    }
    let world = GridWorld::default();
    let mut ai = MobAi::default();
    let mut rng = MobRandom(mc_random::RandomSource::create(i64_of(case, "seed")?));
    let mut running = false;
    let mut shots = 0;
    let mut power = 0.0_f32;
    let mut out = String::from("value");
    for i in 0..i64_of(case, "steps")? {
        let mut actions: Vec<AiAction> = Vec::new();
        {
            let mut ctx = GoalCtx {
                mob: &mut mob,
                world: &world,
                nav: &mut ai.navigation,
                controls: &mut ai.controls,
                actions: &mut actions,
                random: &mut rng,
                sensing: None,
            };
            if !running {
                if goal.can_use(&mut ctx) {
                    goal.start(&mut ctx);
                    running = true;
                }
            } else if goal.can_continue_to_use(&mut ctx) {
                goal.tick(&mut ctx);
            } else {
                goal.stop(&mut ctx);
                running = false;
            }
        }
        for action in &actions {
            if let AiAction::ShootArrow { power: p, .. } = action {
                shots += 1;
                power = *p;
            }
        }
        // LivingEntity.updatingUsingItem: the using-item counter advances while the item is in use.
        if mob.is_using_item {
            mob.use_item_ticks += 1;
        }
        let (see, att, st, cw, bw) = goal.parity_state();
        let ut = if mob.is_using_item { mob.use_item_ticks } else { 0 };
        let draw = rng.0.next_float();
        out.push_str(&format!(
            " s{i}:r={},see={see},att={att},st={st},cw={},bw={},use={},ut={ut},shots={shots},pow={:08x},rng={:08x}",
            running as i32,
            cw as i32,
            bw as i32,
            mob.is_using_item as i32,
            power.to_bits(),
            draw.to_bits(),
        ));
    }
    Ok(out)
}

/// `SwellGoal` trace: the oracle's `swell` op.
fn swell(case: &Value) -> Result<String, String> {
    let origin = Vec3::new(0.5, 64.0, 0.5);
    let dx = f64_of(case, "dx")?;
    let dz = f64_of(case, "dz")?;
    let mut mob = mob_at(origin, "minecraft:creeper", 0.6, 1.7);
    mob.target = Some(zombie_at(Vec3::new(origin.x + dx, origin.y, origin.z + dz)));
    mob.swell_dir = i64_of(case, "swell_dir")? as i32;
    let world = GridWorld::default();
    let mut ai = MobAi::default();
    let mut rng = MobRandom(mc_random::RandomSource::create(i64_of(case, "seed")?));
    let mut goal = SwellGoal::new();
    let mut running = false;
    let mut out = String::from("value");
    for i in 0..i64_of(case, "steps")? {
        let mut actions: Vec<AiAction> = Vec::new();
        {
            let mut ctx = GoalCtx {
                mob: &mut mob,
                world: &world,
                nav: &mut ai.navigation,
                controls: &mut ai.controls,
                actions: &mut actions,
                random: &mut rng,
                sensing: None,
            };
            if !running {
                if goal.can_use(&mut ctx) {
                    goal.start(&mut ctx);
                    running = true;
                }
            } else if goal.can_continue_to_use(&mut ctx) {
                goal.tick(&mut ctx);
            } else {
                goal.stop(&mut ctx);
                running = false;
            }
        }
        let draw = rng.0.next_float();
        out.push_str(&format!(" s{i}:r={},dir={},rng={:08x}", running as i32, mob.swell_dir, draw.to_bits()));
    }
    Ok(out)
}

/// `LeapAtTargetGoal` start: the oracle's `leap` op.
fn leap(case: &Value) -> Result<String, String> {
    let at = vec_of(case, "mob")?;
    let target = vec_of(case, "target")?;
    let movement = vec_of(case, "movement")?;
    let yd = f64_of(case, "yd")? as f32;
    let mut mob = mob_at(Vec3::new(at.x, 64.0, at.z), "minecraft:zombie", 0.6, 1.95);
    mob.delta_movement = movement;
    mob.target = Some(zombie_at(Vec3::new(target.x, 64.0, target.z)));
    let world = GridWorld::default();
    let mut ai = MobAi::default();
    let mut random = FirstDraw;
    let mut goal = LeapAtTargetGoal::new(yd);
    let mut actions: Vec<AiAction> = Vec::new();
    let mut ctx = GoalCtx {
        mob: &mut mob,
        world: &world,
        nav: &mut ai.navigation,
        controls: &mut ai.controls,
        actions: &mut actions,
        random: &mut random,
        sensing: None,
    };
    if !goal.can_use(&mut ctx) {
        return Err("canUse is false for a leap case".into());
    }
    goal.start(&mut ctx);
    let d = mob.delta_movement;
    Ok(format!("value {:016x} {:016x} {:016x}", d.x.to_bits(), d.y.to_bits(), d.z.to_bits()))
}

fn bits(v: f64) -> String {
    format!("{:016x}", v.to_bits())
}

fn bits3(v: Vec3) -> String {
    format!("{},{},{}", bits(v.x), bits(v.y), bits(v.z))
}

/// `EntityType.getDimensions().eyeHeight()` of a mob type, from the data record (`EntityTypes` `eyeHeight(...)`).
fn eye_height_of(type_name: &str) -> f64 {
    mc_data::entity::EntityType::from_name(type_name).expect("entity type").record().eye_height as f64
}

/// `Witch.performRangedAttack` (the oracle's `witch` op): the potion, the spawn point, the velocity (the spread is zeroed
/// by the oracle) and the witch's stream after the pitch roll.
fn witch(case: &Value) -> Result<String, String> {
    let feet = Vec3::new(0.5, 64.0, 0.5);
    // `getEyeY()` = `getY() + getEyeHeight()` (witch 1.62).
    let eye_y = feet.y + eye_height_of("minecraft:witch");
    let raider = flag(case, "raider")?;
    let target = ThrowTarget {
        pos: Vec3::new(feet.x + f64_of(case, "dx")?, feet.y, feet.z + f64_of(case, "dz")?),
        delta: vec_of(case, "delta")?,
        eye_y: feet.y + eye_height_of(if raider { "minecraft:vindicator" } else { "minecraft:zombie" }),
        health: f64_of(case, "health")? as f32,
        is_raider: flag(case, "raider")?,
        has_slowness: flag(case, "slowness")?,
        has_poison: flag(case, "poison")?,
        has_weakness: flag(case, "weakness")?,
    };
    let mut rng = mc_random::RandomSource::create(i64_of(case, "seed")?);
    let plan = plan_throw(feet, eye_y, &target, || rng.next_float());
    // `Witch`: the throw sound's pitch roll is drawn from the witch's stream after the aim.
    let _pitch = rng.next_float();
    let mut spread = mc_random::GameRng::from_seed(0);
    let vel = shoot_direction(plan.xd, plan.yd + plan.dist * 0.2, plan.zd, plan.pow, 0.0, &mut spread);
    Ok(format!(
        "value potion={} clears={} spawn={} vel={} rng={:08x}",
        plan.potion,
        plan.clears_target as u8,
        bits3(plan.spawn),
        bits3(vel),
        rng.next_float().to_bits()
    ))
}

/// `AbstractSkeleton.performRangedAttack` (the oracle's `shot` op): the arrow's spawn point and velocity (the spread is
/// zeroed by the oracle). The base damage is not compared: its draws come from the arrow's unseeded stream in vanilla.
fn shot(case: &Value) -> Result<String, String> {
    let feet = Vec3::new(0.5, 64.0, 0.5);
    // The skeleton's `getEyeY()` (`getY() + getEyeHeight()`, skeleton 1.74 from the record).
    let eye_y = feet.y + eye_height_of("minecraft:skeleton");
    let target_feet = Vec3::new(feet.x + f64_of(case, "dx")?, feet.y, feet.z + f64_of(case, "dz")?);
    // The target is a zombie (1.95 blocks tall).
    let aim = skeleton_arrow_aim(feet, eye_y, target_feet, 1.95);
    let spawn = Vec3::new(feet.x, eye_y - MOB_ARROW_SPAWN_EYE_OFFSET, feet.z);
    let mut spread = mc_random::GameRng::from_seed(0);
    let vel = shoot_direction(aim.xd, aim.yd + aim.dist * 0.20000000298023224, aim.zd, 1.6, 0.0, &mut spread);
    Ok(format!("value spawn={} vel={}", bits3(spawn), bits3(vel)))
}

impl TeleportDraws for MobRandom {
    fn draw_double(&mut self) -> f64 {
        self.0.next_double()
    }
    fn draw_int(&mut self, bound: i32) -> i32 {
        self.0.next_int_bound(bound)
    }
}

/// `Enderman.teleport()` (the oracle's `teleport` op, `Enderman`): the destination and the stream after it.
fn enderman_teleport(case: &Value) -> Result<String, String> {
    let origin = Vec3::new(0.5, 64.0, 0.5);
    let mut rng = MobRandom(mc_random::RandomSource::create(i64_of(case, "seed")?));
    let dest = random_teleport_destination(origin, &mut rng);
    Ok(format!("value dest={} rng={:08x}", bits3(dest), rng.0.next_float().to_bits()))
}

/// `Enderman.teleportTowards` (the oracle's `towards` op, `Enderman`) aimed at a zombie at `dx`, `dz`.
fn enderman_towards(case: &Value) -> Result<String, String> {
    let origin = Vec3::new(0.5, 64.0, 0.5);
    let target = Vec3::new(origin.x + f64_of(case, "dx")?, origin.y, origin.z + f64_of(case, "dz")?);
    // The enderman is 2.9 blocks tall (`EntityTypes.ENDERMAN`); the zombie's eye is its eye height above its feet.
    let height = 2.9_f32 as f64;
    let target_eye_y = target.y + eye_height_of("minecraft:zombie");
    let mut rng = MobRandom(mc_random::RandomSource::create(i64_of(case, "seed")?));
    let dest = teleport_towards_destination(origin, height, target, target_eye_y, &mut rng);
    Ok(format!("value dest={} rng={:08x}", bits3(dest), rng.0.next_float().to_bits()))
}

/// A line-of-sight blocker across the sight line of the case (the oracle's `wall`): a stone column from y 60 to 72 at the
/// midpoint between the mob and the target. The world then answers sight from its blocks.
fn wall(world: &mut GridWorld, origin: Vec3, dx: f64, dz: f64) {
    let x = (origin.x + dx * 0.5).floor() as i32;
    let z = (origin.z + dz * 0.5).floor() as i32;
    for y in 60..=72 {
        world.set(x, y, z, "minecraft:stone");
    }
    world.blocks_block_sight = true;
}

/// The level events of one tick, in the oracle's log form (`L <type> <x>,<y>,<z> <data>;`).
fn events_of(actions: &[AiAction]) -> String {
    let mut out = String::new();
    for action in actions {
        if let AiAction::LevelEvent { event, pos, data } = action {
            out.push_str(&format!("L {event} {},{},{} {data};", pos.x, pos.y, pos.z));
        }
    }
    out
}

/// `BlazeAttackGoal` trace: the oracle's `blaze` op (`Blaze`), with the melee and the volley recorded.
fn blaze(case: &Value) -> Result<String, String> {
    let origin = Vec3::new(0.5, 64.0, 0.5);
    let dx = f64_of(case, "dx")?;
    let dz = f64_of(case, "dz")?;
    let mut mob = mob_at(origin, "minecraft:blaze", 0.6, 1.8);
    // `Blaze.getFollowDistance` is the FOLLOW_RANGE attribute, 48.0 (`Blaze.createAttributes`).
    mob.follow_range = 48.0;
    mob.target = Some(zombie_at(Vec3::new(origin.x + dx, origin.y, origin.z + dz)));
    let mut world = GridWorld::default();
    if flag(case, "wall")? {
        wall(&mut world, origin, dx, dz);
    }
    let mut ai = MobAi::default();
    let mut rng = MobRandom(mc_random::RandomSource::create(i64_of(case, "seed")?));
    let mut goal = BlazeAttackGoal::new();
    goal.seed_parity_state(i64_of(case, "attack_time")? as i32, i64_of(case, "last_seen")? as i32);
    let mut running = false;
    let mut charged = false;
    let mut melee = 0;
    let mut fireballs = 0;
    let mut out = String::from("value");
    for i in 0..i64_of(case, "steps")? {
        let mut actions: Vec<AiAction> = Vec::new();
        {
            let mut ctx = GoalCtx {
                mob: &mut mob,
                world: &world,
                nav: &mut ai.navigation,
                controls: &mut ai.controls,
                actions: &mut actions,
                random: &mut rng,
                sensing: None,
            };
            if !running {
                if goal.can_use(&mut ctx) {
                    goal.start(&mut ctx);
                    running = true;
                }
            } else if goal.can_continue_to_use(&mut ctx) {
                goal.tick(&mut ctx);
            } else {
                goal.stop(&mut ctx);
                running = false;
            }
        }
        let mut spawn = String::new();
        for action in &actions {
            match action {
                AiAction::BlazeCharged(value) => charged = *value,
                AiAction::MeleeAttack { .. } => melee += 1,
                AiAction::ShootSmallFireball { dir } => {
                    fireballs += 1;
                    let (pos, velocity) = small_fireball_spawn(mob.pos, mob.bb_height as f64, *dir);
                    spawn = format!(" sp={}|{}", bits3(pos), bits3(velocity));
                }
                _ => {}
            }
        }
        let (step, attack_time, last_seen) = goal.parity_state();
        let draw = rng.0.next_float();
        out.push_str(&format!(
            " s{i}:r={},st={step},at={attack_time},ls={last_seen},ch={},mel={melee},fb={fireballs}{spawn},ev={},rng={:08x}",
            running as i32,
            charged as i32,
            events_of(&actions),
            draw.to_bits(),
        ));
    }
    Ok(out)
}

/// `GhastShootFireballGoal` trace: the oracle's `ghast` op (`Ghast`), with the charge and the shot recorded.
fn ghast(case: &Value) -> Result<String, String> {
    let origin = Vec3::new(0.5, 64.0, 0.5);
    let dx = f64_of(case, "dx")?;
    let dz = f64_of(case, "dz")?;
    let mut mob = mob_at(origin, "minecraft:ghast", 4.0, 4.0);
    // The view vector is the head's: `LivingEntity.getViewYRot` (`LivingEntity`).
    mob.y_head_rot = f64_of(case, "yaw")? as f32;
    mob.x_rot = f64_of(case, "pitch")? as f32;
    mob.target = Some(zombie_at(Vec3::new(origin.x + dx, origin.y, origin.z + dz)));
    let mut world = GridWorld::default();
    if flag(case, "wall")? {
        wall(&mut world, origin, dx, dz);
    }
    let mut ai = MobAi::default();
    let mut rng = MobRandom(mc_random::RandomSource::create(i64_of(case, "seed")?));
    let mut goal = GhastShootFireballGoal::new();
    let mut running = false;
    let mut charging = false;
    let mut fireballs = 0;
    let mut out = String::from("value");
    for i in 0..i64_of(case, "steps")? {
        let mut actions: Vec<AiAction> = Vec::new();
        {
            let mut ctx = GoalCtx {
                mob: &mut mob,
                world: &world,
                nav: &mut ai.navigation,
                controls: &mut ai.controls,
                actions: &mut actions,
                random: &mut rng,
                sensing: None,
            };
            if !running {
                if goal.can_use(&mut ctx) {
                    goal.start(&mut ctx);
                    running = true;
                }
            } else if goal.can_continue_to_use(&mut ctx) {
                goal.tick(&mut ctx);
            } else {
                goal.stop(&mut ctx);
                running = false;
            }
        }
        let mut spawn = String::new();
        for action in &actions {
            match action {
                AiAction::GhastCharging(value) => charging = *value,
                AiAction::ShootLargeFireball { dir, view } => {
                    fireballs += 1;
                    let (pos, velocity) = large_fireball_spawn(mob.pos, mob.bb_height as f64, *dir, *view);
                    spawn = format!(" sp={}|{}", bits3(pos), bits3(velocity));
                }
                _ => {}
            }
        }
        let draw = rng.0.next_float();
        out.push_str(&format!(
            " s{i}:r={},ct={},ch={},fb={fireballs}{spawn},ev={},rng={:08x}",
            running as i32,
            goal.parity_charge_time(),
            charging as i32,
            events_of(&actions),
            draw.to_bits(),
        ));
    }
    Ok(out)
}

fn run_case(case: &Value) -> Result<String, String> {
    match case.get("op").and_then(Value::as_str).ok_or("no op")? {
        "bow" => bow(case),
        "swell" => swell(case),
        "leap" => leap(case),
        "witch" => witch(case),
        "shot" => shot(case),
        "blaze" => blaze(case),
        "ghast" => ghast(case),
        "teleport" => enderman_teleport(case),
        "towards" => enderman_towards(case),
        other => Err(format!("unsupported op {other}")),
    }
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe mob_combat <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[3]);
            std::process::exit(2);
        }
    };
    let mut out = String::new();
    // The `stare` op runs on one test server for every case (booted on the first one), the other ops on GridWorld.
    let mut stage: Option<crate::mob_stare::Stage> = None;
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        out.push_str(&format!("case {index}\n"));
        match serde_json::from_str::<Value>(line) {
            Ok(case) if case.get("op").and_then(Value::as_str) == Some("stare") => {
                if stage.is_none() {
                    match crate::mob_stare::Stage::boot() {
                        Ok(booted) => stage = Some(booted),
                        Err(error) => {
                            eprintln!("parity-probe: {error}");
                            std::process::exit(2);
                        }
                    }
                }
                match crate::mob_stare::run_case(stage.as_mut().expect("booted above"), &case) {
                    Ok(value) => out.push_str(&format!("{value}\n")),
                    Err(error) => out.push_str(&format!("error {error}\n")),
                }
            }
            Ok(case) => match run_case(&case) {
                Ok(value) => out.push_str(&format!("{value}\n")),
                Err(error) => out.push_str(&format!("error {error}\n")),
            },
            Err(error) => out.push_str(&format!("error json {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
