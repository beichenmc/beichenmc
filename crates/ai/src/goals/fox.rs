//! Fox behaviour goals (`Fox`): `SleepGoal`, `PerchAndSearchGoal` and
//! `SeekShelterGoal`, over the `FoxBehaviorGoal` reads. The fox's state is the
//! server's [`FoxView`](crate::world::FoxView) snapshot; the flag writes go out as `AiAction`s.

use mc_data::math::{BlockPos, Vec3};

use crate::action::AiAction;
use crate::goal::{reduced_tick_delay, Flag, Flags, Goal, GoalCtx};
use crate::goals::doors::MoveToBlockGoal;
use crate::goals::restrict::FleeSunGoal;
use crate::goals::TargetGoalBase;
use crate::targeting::TargetingConditions;
use crate::world::{EntityRef, FoxView, PathMob};

/// `Fox.setFlag` bits (`Fox`): the `DATA_FLAGS_ID` byte.
pub mod flag {
    pub const SITTING: i32 = 1;
    pub const CROUCHING: i32 = 4;
    pub const INTERESTED: i32 = 8;
    pub const POUNCING: i32 = 16;
    pub const SLEEPING: i32 = 32;
    pub const FACEPLANTED: i32 = 64;
    pub const DEFENDING: i32 = 128;
}

/// `Fox.isSleeping`, `isSitting`, … as the snapshot holds them.
fn view(ctx: &GoalCtx<'_>) -> FoxView {
    ctx.mob.fox.unwrap_or_default()
}

/// `FoxBehaviorGoal.hasShelter` (`Fox`): no sky above the fox's top (`BlockPos.containing(getX(),
/// maxY, getZ())`), and a walkable cell for it (`getWalkTargetValue >= 0`).
fn has_shelter(ctx: &GoalCtx<'_>) -> bool {
    let max_y = ctx.mob.pos.y + f64::from(ctx.mob.bb_height);
    let fox_pos = BlockPos::new(
        ctx.mob.pos.x.floor() as i32,
        max_y.floor() as i32,
        ctx.mob.pos.z.floor() as i32,
    );
    !ctx.world.can_see_sky(fox_pos) && ctx.world.walk_target_value(fox_pos) >= 0.0
}

/// `FoxBehaviorGoal.alertable` (`Fox`): a living entity the fox's selector accepts is within 12 blocks
/// (the server's answer, [`FoxView::alertable`]).
fn alertable(ctx: &GoalCtx<'_>) -> bool {
    view(ctx).alertable
}

/// `Fox.SleepGoal` (`Fox`).
pub struct SleepGoal {
    /// `countdown`, drawn from the fox's random on first use (the goal is built without the mob's random).
    countdown: Option<i32>,
}

impl SleepGoal {
    /// `WAIT_TIME_BEFORE_SLEEP = reducedTickDelay(140)` (`Fox`).
    fn wait_time() -> i32 {
        reduced_tick_delay(140)
    }

    pub fn new() -> Self {
        Self { countdown: None }
    }

    /// `SleepGoal.canSleep` (`Fox`).
    fn can_sleep(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let countdown = match self.countdown {
            Some(c) => c,
            None => {
                let c = ctx.random.next_int(Self::wait_time());
                self.countdown = Some(c);
                c
            }
        };
        if countdown > 0 {
            self.countdown = Some(countdown - 1);
            return false;
        }
        let v = view(ctx);
        ctx.mob.is_bright_outside && has_shelter(ctx) && !alertable(ctx) && !v.in_powder_snow
    }
}

impl Default for SleepGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for SleepGoal {
    /// `SleepGoal.canUse` (`Fox`): standing still, and `canSleep() || isSleeping()`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.xxa != 0.0 || ctx.mob.yya != 0.0 || ctx.mob.zza != 0.0 {
            return false;
        }
        self.can_sleep(ctx) || view(ctx).sleeping
    }

    /// `SleepGoal.canContinueToUse` (`Fox`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.can_sleep(ctx)
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look, Flag::Jump])
    }

    /// `SleepGoal.start` (`Fox`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::SITTING, value: false });
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::CROUCHING, value: false });
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::INTERESTED, value: false });
        ctx.mob.jumping = false;
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::SLEEPING, value: true });
        ctx.nav.stop();
        let p = ctx.mob.pos;
        ctx.controls.move_control.set_wanted_position(p.x, p.y, p.z, 0.0);
    }

    /// `SleepGoal.stop` (`Fox`): a fresh countdown, then `clearStates`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.countdown = Some(ctx.random.next_int(Self::wait_time()));
        ctx.actions.push(AiAction::FoxClearStates);
    }
}

/// `Fox.PerchAndSearchGoal` (`Fox`): the fox sits and looks around for a while.
pub struct PerchAndSearchGoal {
    rel_x: f64,
    rel_z: f64,
    look_time: i32,
    looks_remaining: i32,
}

impl PerchAndSearchGoal {
    pub fn new() -> Self {
        Self { rel_x: 0.0, rel_z: 0.0, look_time: 0, looks_remaining: 0 }
    }

    /// `PerchAndSearchGoal.resetLook` (`Fox`).
    fn reset_look(&mut self, ctx: &mut GoalCtx<'_>) {
        let rnd = std::f64::consts::TAU * ctx.random.next_double();
        self.rel_x = rnd.cos();
        self.rel_z = rnd.sin();
        self.look_time = self.adjusted_tick_delay(80 + ctx.random.next_int(20));
    }
}

impl Default for PerchAndSearchGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for PerchAndSearchGoal {
    /// `PerchAndSearchGoal.canUse` (`Fox`). `isPouncing` is false: the port's fox does not pounce
    /// yet (`FoxPounceGoal` is not ported).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let v = view(ctx);
        ctx.mob.last_hurt_by_mob.is_none()
            && ctx.random.next_float() < 0.02
            && !v.sleeping
            && ctx.target().is_none()
            && ctx.nav.is_done()
            && !alertable(ctx)
            && !v.crouching
    }

    /// `PerchAndSearchGoal.canContinueToUse` (`Fox`).
    fn can_continue_to_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        self.looks_remaining > 0
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }

    /// `PerchAndSearchGoal.start` (`Fox`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.reset_look(ctx);
        self.looks_remaining = 2 + ctx.random.next_int(3);
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::SITTING, value: true });
        ctx.nav.stop();
    }

    /// `PerchAndSearchGoal.stop` (`Fox`).
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::SITTING, value: false });
    }

    /// `PerchAndSearchGoal.tick` (`Fox`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.look_time -= 1;
        if self.look_time <= 0 {
            self.looks_remaining -= 1;
            self.reset_look(ctx);
        }
        let (x, y, z) = (ctx.mob.pos.x + self.rel_x, ctx.eye_y(), ctx.mob.pos.z + self.rel_z);
        let (y_speed, x_angle) = (ctx.mob.max_head_y_rot, ctx.mob.max_head_x_rot);
        ctx.controls.look_control.set_look_at(x, y, z, y_speed, x_angle);
    }
}

/// `Fox.SeekShelterGoal` (`Fox`): a `FleeSunGoal` the fox runs when it is in the open in daylight
/// (or in a thunderstorm), on a 100-tick interval.
pub struct SeekShelterGoal {
    inner: FleeSunGoal,
    interval: i32,
}

impl SeekShelterGoal {
    pub fn new(speed_modifier: f64) -> Self {
        Self { inner: FleeSunGoal::new(speed_modifier), interval: reduced_tick_delay(100) }
    }
}

impl Goal for SeekShelterGoal {
    /// `SeekShelterGoal.canUse` (`Fox`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if view(ctx).sleeping || ctx.target().is_some() {
            return false;
        }
        let pos = BlockPos::new(
            ctx.mob.pos.x.floor() as i32,
            ctx.mob.pos.y.floor() as i32,
            ctx.mob.pos.z.floor() as i32,
        );
        if view(ctx).is_thundering && ctx.world.can_see_sky(pos) {
            return self.inner.set_wanted_pos(ctx);
        }
        if self.interval > 0 {
            self.interval -= 1;
            return false;
        }
        self.interval = 100;
        ctx.mob.is_bright_outside && ctx.world.can_see_sky(pos) && !view(ctx).in_village && self.inner.set_wanted_pos(ctx)
    }

    /// `FleeSunGoal.canContinueToUse`: the path is still running.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }

    /// `SeekShelterGoal.start` (`Fox`): `clearStates`, then the flee path.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::FoxClearStates);
        self.inner.start(ctx);
    }
}

/// `Fox.FoxEatBerriesGoal` (`Fox`): walk to a ripe sweet berry bush (age 2 or more) or a cave vine with
/// glow berries, wait 40 ticks at it, then pick it, if mob griefing is on.
pub struct FoxEatBerriesGoal {
    base: MoveToBlockGoal,
    ticks_waited: i32,
}

impl FoxEatBerriesGoal {
    /// `FoxEatBerriesGoal.WAIT_TICKS` (`Fox`).
    const WAIT_TICKS: i32 = 40;

    /// `new FoxEatBerriesGoal(speed, searchRange, verticalSearchRange)` (`Fox`), with its
    /// `acceptedDistance` (`2.0`) and `shouldRecalculatePath` (`tryTicks % 100`).
    pub fn new(speed_modifier: f64, search_range: i32, vertical_search_range: i32) -> Self {
        Self {
            base: MoveToBlockGoal::new(speed_modifier, search_range, vertical_search_range)
                .with_accepted_distance(2.0)
                .with_recalc_interval(100),
            ticks_waited: 0,
        }
    }

    /// `FoxEatBerriesGoal.isValidTarget` (`Fox`): a sweet berry bush at age 2 or more, or a block whose
    /// `berries` property is set (`CaveVines.hasGlowBerries`).
    fn is_valid_target(ctx: &GoalCtx<'_>, pos: BlockPos) -> bool {
        let state = ctx.world.block_state(pos);
        let ripe_bush = state.block().name() == "minecraft:sweet_berry_bush"
            && state.property("age").and_then(|a| a.parse::<i32>().ok()).is_some_and(|a| a >= 2);
        ripe_bush || state.property("berries") == Some("true")
    }
}

impl Goal for FoxEatBerriesGoal {
    /// `FoxEatBerriesGoal.canUse` (`Fox`): `!isSleeping() && super.canUse()`, and the base's
    /// `MoveToBlockGoal.canUse` (`MoveToBlockGoal`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if view(ctx).sleeping {
            return false;
        }
        if self.base.next_start_tick > 0 {
            self.base.next_start_tick -= 1;
            return false;
        }
        self.base.next_start_tick = self.base.next_start_tick(ctx);
        self.base.find_nearest_block(ctx, Self::is_valid_target)
    }

    /// `MoveToBlockGoal.canContinueToUse` (`MoveToBlockGoal`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.base.base_can_continue_to_use(ctx, Self::is_valid_target)
    }

    fn flags(&self) -> Flags {
        MoveToBlockGoal::base_flags()
    }

    /// `FoxEatBerriesGoal.start` (`Fox`): `ticksWaited = 0`, `setSitting(false)`, then the base start.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.ticks_waited = 0;
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::SITTING, value: false });
        self.base.base_start(ctx);
    }

    /// `FoxEatBerriesGoal.tick` (`Fox`): the 40-tick wait at the target, then `onReachedTarget`; a 5%
    /// sniff while on the way (`FOX_SNIFF`), then the base tick.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if self.base.is_reached_target() {
            if self.ticks_waited >= Self::WAIT_TICKS {
                self.on_reached_target(ctx);
            } else {
                self.ticks_waited += 1;
            }
        } else if ctx.random.next_float() < 0.05 {
            ctx.actions.push(AiAction::MobSound { name: "minecraft:entity.fox.sniff".into(), volume: 1.0, pitch: 1.0 });
        }
        self.base.base_tick(ctx);
    }
}

impl FoxEatBerriesGoal {
    /// `FoxEatBerriesGoal.onReachedTarget` (`Fox`): with mob griefing, pick the bush or the glow berries.
    fn on_reached_target(&mut self, ctx: &mut GoalCtx<'_>) {
        if !ctx.world.mob_griefing() {
            return;
        }
        let pos = self.base.block_pos;
        let state = ctx.world.block_state(pos);
        if state.block().name() == "minecraft:sweet_berry_bush" {
            ctx.actions.push(AiAction::FoxPickSweetBerries { pos });
        } else if state.property("berries") == Some("true") {
            ctx.actions.push(AiAction::FoxPickGlowBerry { pos });
        }
    }
}

/// `Fox.isPathClear` (`Fox`): six samples along the line from the fox to the target, each checking the
/// three blocks above the sample for replaceable cells (`canBeReplaced`). Float and double arithmetic follow Java's
/// (`i / 6.0F` is a float division), and a vertical or zero slope takes the same branch as vanilla.
pub fn is_path_clear(ctx: &GoalCtx<'_>, from: Vec3, to: Vec3) -> bool {
    let zdiff = to.z - from.z;
    let xdiff = to.x - from.x;
    let slope = zdiff / xdiff;
    for i in 0..6 {
        let frac = f64::from(i as f32 / 6.0);
        let z = if slope == 0.0 { 0.0 } else { zdiff * frac };
        let x = if slope == 0.0 { xdiff * frac } else { z / slope };
        for j in 1..4 {
            let p = BlockPos::new(
                (from.x + x).floor() as i32,
                (from.y + f64::from(j)).floor() as i32,
                (from.z + z).floor() as i32,
            );
            if !ctx.world.block_state(p).physics().replaceable {
                return false;
            }
        }
    }
    true
}

/// `Mth.rotLerp` (`Mth`): `a + t * wrapDegrees(b - a)`.
fn rot_lerp(t: f32, a: f32, b: f32) -> f32 {
    let mut diff = (b - a) % 360.0;
    if diff >= 180.0 {
        diff -= 360.0;
    }
    if diff < -180.0 {
        diff += 360.0;
    }
    a + t * diff
}

/// Java's `Math.signum` (returns `0` for zero, unlike `f64::signum`).
fn java_signum(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        x
    }
}

/// `Vec3.distanceToSqr` between two feet positions.
fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

/// `Fox.STALKABLE_PREY` (`Fox:…`): `Chicken` or `Rabbit`.
fn stalkable_prey(target: &EntityRef) -> bool {
    matches!(target.type_name, "minecraft:chicken" | "minecraft:rabbit")
}

/// `Fox.StalkPreyGoal` (`Fox`): a fox more than 6 blocks from its chicken or rabbit creeps up on it,
/// crouching once within 6 blocks.
pub struct StalkPreyGoal;

impl Goal for StalkPreyGoal {
    /// `StalkPreyGoal.canUse` (`Fox`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let v = view(ctx);
        if v.sleeping {
            return false;
        }
        let Some(target) = ctx.target() else { return false };
        stalkable_prey(&target)
            && dist_sqr(ctx.mob.pos, target.pos) > 36.0
            && !v.crouching
            && !v.interested
            && !ctx.mob.jumping
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }

    /// `StalkPreyGoal.start` (`Fox`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::SITTING, value: false });
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::FACEPLANTED, value: false });
    }

    /// `StalkPreyGoal.stop` (`Fox`): crouch and interest when the line is clear, else neither.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        match ctx.target() {
            Some(target) if is_path_clear(ctx, ctx.mob.pos, target.pos) => {
                ctx.actions.push(AiAction::FoxSetFlag { flag: flag::INTERESTED, value: true });
                ctx.actions.push(AiAction::FoxSetFlag { flag: flag::CROUCHING, value: true });
                ctx.nav.stop();
                ctx.controls.look_control.set_look_at_target(&target, ctx.mob.max_head_y_rot, ctx.mob.max_head_x_rot);
            }
            _ => {
                ctx.actions.push(AiAction::FoxSetFlag { flag: flag::INTERESTED, value: false });
                ctx.actions.push(AiAction::FoxSetFlag { flag: flag::CROUCHING, value: false });
            }
        }
    }

    /// `StalkPreyGoal.tick` (`Fox`): look at the prey; within 6 blocks, crouch and stop; else walk
    /// toward it at speed 1.5 (`navigation.moveTo(target, 1.5)`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(target) = ctx.target() else { return };
        ctx.controls.look_control.set_look_at_target(&target, ctx.mob.max_head_y_rot, ctx.mob.max_head_x_rot);
        if dist_sqr(ctx.mob.pos, target.pos) <= 36.0 {
            ctx.actions.push(AiAction::FoxSetFlag { flag: flag::INTERESTED, value: true });
            ctx.actions.push(AiAction::FoxSetFlag { flag: flag::CROUCHING, value: true });
            ctx.nav.stop();
        } else {
            // `navigation.moveTo(target, 1.5)`: a `null` path (`createPath` failed) moves nothing.
            let path = ctx.nav.create_path_to_entity(ctx.world, ctx.mob, &target, 0);
            ctx.nav.move_to(ctx.world, ctx.mob, path, 1.5);
        }
    }
}

/// `Fox.FoxPounceGoal` (`Fox`): a fully crouched fox with a clear line to its target jumps at it,
/// and once within 2 blocks it hits the target (`doHurtTarget`). It is not interruptible. The crouch ramp and the
/// flags are the server's (`tick_wake`, `set_flag`).
pub struct FoxPounceGoal;

impl FoxPounceGoal {
    /// `FoxPounceGoal.canUse`'s `isFullyCrouched` and clear-path checks (`Fox`). The vanilla
    /// `createPath(target, 0)` call is not made: it only refreshes the navigation path, which the pounce does not
    /// read (the pounce stops the navigation at start), so the port skips it. The target's motion-direction gate
    /// (`Fox`) is skipped too: the snapshot carries no velocity.
    fn can_pounce(ctx: &mut GoalCtx<'_>) -> bool {
        if !view(ctx).fully_crouched {
            return false;
        }
        let Some(target) = ctx.target() else { return false };
        let clear = is_path_clear(ctx, ctx.mob.pos, target.pos);
        if !clear {
            ctx.actions.push(AiAction::FoxSetFlag { flag: flag::CROUCHING, value: false });
            ctx.actions.push(AiAction::FoxSetFlag { flag: flag::INTERESTED, value: false });
        }
        clear
    }
}

impl Goal for FoxPounceGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        Self::can_pounce(ctx)
    }

    /// `FoxPounceGoal.canContinueToUse` (`Fox`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(_target) = ctx.target() else { return false };
        let yd = ctx.mob.delta_movement.y;
        (!(yd * yd < 0.05) || !(ctx.mob.x_rot.abs() < 15.0) || !ctx.mob.on_ground) && !view(ctx).faceplanted
    }

    fn is_interruptable(&self) -> bool {
        false
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Jump])
    }

    /// `FoxPounceGoal.start` (`Fox`): jump, pounce flag on, look at the target, and launch toward it.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.mob.jumping = true;
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::POUNCING, value: true });
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::INTERESTED, value: false });
        if let Some(target) = ctx.target() {
            ctx.controls.look_control.set_look_at_target(&target, 60.0, 30.0);
            let (dx, dy, dz) = (target.pos.x - ctx.mob.pos.x, target.pos.y - ctx.mob.pos.y, target.pos.z - ctx.mob.pos.z);
            let len = (dx * dx + dy * dy + dz * dz).sqrt();
            let (ux, uz) = if len > 0.0 { (dx / len, dz / len) } else { (0.0, 0.0) };
            let m = ctx.mob.delta_movement;
            ctx.mob.delta_movement = Vec3::new(m.x + ux * 0.8, m.y + 0.9, m.z + uz * 0.8);
        }
        ctx.nav.stop();
    }

    /// `FoxPounceGoal.stop` (`Fox`).
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::CROUCHING, value: false });
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::INTERESTED, value: false });
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::POUNCING, value: false });
    }

    /// `FoxPounceGoal.tick` (`Fox`): look at the target, pitch the body along its flight, hit it within
    /// 2 blocks, or plant on snow.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let target = ctx.target();
        if let Some(t) = &target {
            ctx.controls.look_control.set_look_at_target(t, 60.0, 30.0);
        }
        if !view(ctx).faceplanted {
            let mv = ctx.mob.delta_movement;
            if mv.y * mv.y < 0.03 && ctx.mob.x_rot != 0.0 {
                ctx.mob.x_rot = rot_lerp(0.2, ctx.mob.x_rot, 0.0);
            } else {
                let direction = (mv.x * mv.x + mv.z * mv.z).sqrt();
                let upwards_bias = if ctx.mob.jumping && mv.y > 0.0 { 6.5 } else { 1.0 };
                let biased_y = mv.y * upwards_bias;
                let len = (direction * direction + biased_y * biased_y).sqrt();
                if len > 9.999_999_747_378_752e-6 {
                    let rotation = java_signum(-biased_y) * (direction / len).acos() * 57.295_776_367_187_5;
                    ctx.mob.x_rot = rotation as f32;
                }
            }
        }
        if let Some(t) = &target {
            if dist_sqr(ctx.mob.pos, t.pos).sqrt() <= 2.0 {
                ctx.actions.push(AiAction::MeleeAttack { target: t.id });
                return;
            }
        }
        let feet_block = BlockPos::new(
            ctx.mob.pos.x.floor() as i32,
            ctx.mob.pos.y.floor() as i32,
            ctx.mob.pos.z.floor() as i32,
        );
        let on_snow = ctx.world.block_state(feet_block).block().name() == "minecraft:snow";
        if ctx.mob.x_rot > 0.0 && ctx.mob.on_ground && (ctx.mob.delta_movement.y as f32) != 0.0 && on_snow {
            ctx.mob.x_rot = 60.0;
            ctx.actions.push(AiAction::SetTarget(None));
            ctx.actions.push(AiAction::FoxSetFlag { flag: flag::FACEPLANTED, value: true });
        }
    }
}

/// `Fox.FaceplantGoal` (`Fox`): a faceplanted fox lies still for `adjustedTickDelay(40)` ticks, then
/// stands up (`setFaceplanted(false)`).
pub struct FaceplantGoal {
    countdown: i32,
}

impl FaceplantGoal {
    pub fn new() -> Self {
        Self { countdown: 0 }
    }
}

impl Default for FaceplantGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for FaceplantGoal {
    /// `FaceplantGoal.canUse` (`Fox`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        view(ctx).faceplanted
    }

    /// `FaceplantGoal.canContinueToUse` (`Fox`): `canUse() && countdown > 0`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.can_use(ctx) && self.countdown > 0
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Look, Flag::Jump, Flag::Move])
    }

    /// `FaceplantGoal.start` (`Fox`).
    fn start(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.countdown = self.adjusted_tick_delay(40);
    }

    /// `FaceplantGoal.stop` (`Fox`).
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::FACEPLANTED, value: false });
    }

    /// `FaceplantGoal.tick` (`Fox`).
    fn tick(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.countdown -= 1;
    }
}

/// `Fox.FoxSearchForItemsGoal` (`Fox`): a fox with an empty main hand, no target, no recent hurt and
/// free to move walks toward a dropped item within 8 blocks (`moveTo(item, 1.2)`), on a 1-in-`reducedTickDelay(10)`
/// roll. The pick-up itself is the mob's loot pickup.
pub struct FoxSearchForItemsGoal;

impl Goal for FoxSearchForItemsGoal {
    /// `FoxSearchForItemsGoal.canUse` (`Fox`), in vanilla's order.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.main_hand != mc_data::item::Item::AIR {
            return false;
        }
        if ctx.target().is_some() || ctx.mob.last_hurt_by_mob.is_some() {
            return false;
        }
        let v = view(ctx);
        if v.sleeping || v.sitting || v.faceplanted {
            return false;
        }
        if ctx.random.next_int(reduced_tick_delay(10)) != 0 {
            return false;
        }
        v.item_pos.is_some()
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }

    /// `FoxSearchForItemsGoal.tick` (`Fox`): walk to the item while the hand stays empty.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if ctx.mob.main_hand != mc_data::item::Item::AIR {
            return;
        }
        if let Some(p) = view(ctx).item_pos {
            ctx.nav.move_to_xyz(ctx.world, ctx.mob, p.x, p.y, p.z, 1.2);
        }
    }

    /// `FoxSearchForItemsGoal.start` (`Fox`): the first walk, the same move.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(p) = view(ctx).item_pos {
            ctx.nav.move_to_xyz(ctx.world, ctx.mob, p.x, p.y, p.z, 1.2);
        }
    }
}

/// The fox's player avoider predicate (`Fox`): `AVOID_PLAYERS.test(entity) && !trusts(entity) &&
/// !isDefending()`. `AVOID_PLAYERS` is `!isDiscrete() && NO_CREATIVE_OR_SPECTATOR` (`Fox`); the
/// creative/spectator part is the goal's default `predicateOnAvoidEntity`.
pub fn avoid_player(e: &EntityRef, mob: &PathMob) -> bool {
    mob.fox.map(|v| !e.discrete && !v.trusts(e) && !v.defending).unwrap_or(true)
}

/// The fox's wolf avoider predicate (`Fox`): `!((Wolf)entity).isTame() && !isDefending()`.
pub fn avoid_wolf(e: &EntityRef, mob: &PathMob) -> bool {
    mob.fox.map(|v| !e.tame.is_some_and(|(tame, _)| tame) && !v.defending).unwrap_or(true)
}

/// The fox's polar bear avoider predicate (`Fox`): `!isDefending()`.
pub fn avoid_polar_bear(_e: &EntityRef, mob: &PathMob) -> bool {
    mob.fox.map(|v| !v.defending).unwrap_or(true)
}

/// `Fox.DefendTrustedTargetGoal` (`Fox`), target priority 3 (`Fox`). A loaded trusted player
/// whose last attacker is new (`timestamp != this.timestamp`) makes that attacker the target, provided the attacker
/// passes `TRUSTED_TARGET_SELECTOR && !trusts` (`Fox`) and `canAttack`. `start` makes the fox defend
/// (`setDefending(true)`, `wakeUp`, FOX_AGGRO, `Fox`).
pub struct DefendTrustedTargetGoal {
    base: TargetGoalBase,
    /// `NearestAttackableTargetGoal.randomInterval` (`reducedTickDelay(10)`).
    random_interval: i32,
    /// `this.timestamp`: the trusted player's hurt stamp the fox last reacted to.
    timestamp: i32,
    /// `trustedLastHurtBy` and the stamp read in `canUse`, consumed by `start`.
    pending: Option<(EntityRef, i32)>,
}

impl DefendTrustedTargetGoal {
    pub fn new() -> Self {
        Self {
            base: TargetGoalBase::new(false, false),
            random_interval: reduced_tick_delay(10),
            timestamp: 0,
            pending: None,
        }
    }
}

impl Default for DefendTrustedTargetGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for DefendTrustedTargetGoal {
    /// `DefendTrustedTargetGoal.canUse` (`Fox`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.pending = None;
        if self.random_interval > 0 && ctx.random.next_int(self.random_interval) != 0 {
            return false;
        }
        let v = view(ctx);
        // `for (trustedReference : getTrustedEntities())`: the first entry that resolves to a loaded living entity
        // decides, whether or not its attacker qualifies.
        let Some(uuid) = v.trusted.iter().flatten().map(|(u, _)| *u).find(|u| ctx.world.owner_view(*u).is_some()) else {
            return false;
        };
        let Some(owner) = ctx.world.owner_view(uuid) else { return false };
        // `trustedLastHurtBy = getLastHurtByMob()` and `timestamp = getLastHurtByMobTimestamp()`; a player with no
        // recorded hurt has no attacker, and its stamp reads as 0.
        let (hurter, ts) = owner.last_hurt_by_mob.map_or((None, 0), |(id, ts)| (Some(id), ts));
        if ts == self.timestamp {
            return false;
        }
        let Some(attacker_id) = hurter else { return false };
        let Some(attacker) = ctx.world.entity_ref(attacker_id) else { return false };
        // `canAttack(trustedLastHurtBy, targetConditions)`: `targetConditions` carries the subselector
        // `TRUSTED_TARGET_SELECTOR && !trusts` (`Fox`) and `range(getFollowDistance())`.
        if !(attacker.has_last_hurt_mob && !v.trusts(&attacker)) {
            return false;
        }
        let conditions = TargetingConditions::for_combat().range(TargetGoalBase::follow_distance(ctx));
        if !self.base.can_attack(ctx, Some(&attacker), &conditions) {
            return false;
        }
        self.pending = Some((attacker, ts));
        true
    }

    /// `DefendTrustedTargetGoal.start` (`Fox`): the attacker becomes the target, then `setDefending(true)`
    /// and `wakeUp()`, with the FOX_AGGRO sound, before `super.start()`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some((attacker, ts)) = self.pending.take() {
            ctx.set_target(Some(&attacker));
            self.base.target_mob = Some(attacker);
            self.timestamp = ts;
            ctx.actions.push(AiAction::MobSound { name: "minecraft:entity.fox.aggro", volume: 1.0, pitch: 1.0 });
            ctx.actions.push(AiAction::FoxSetFlag { flag: flag::DEFENDING, value: true });
            // `Fox.wakeUp()` → `setSleeping(false)`.
            ctx.actions.push(AiAction::FoxSetFlag { flag: flag::SLEEPING, value: false });
        }
        self.base.start();
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.base.can_continue_to_use(ctx)
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.base.stop(ctx);
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Target])
    }
}

/// `Fox.FoxMeleeAttackGoal` (`Fox`), priority 7 (`Fox`): a `MeleeAttackGoal` at speed 1.2 that
/// tracks its target. Its `canUse` refuses a sitting, sleeping, crouching or faceplanted fox, and `start` clears the
/// interested flag. The bite sound (`FOX_BITE`) is the server's, on each melee action.
pub struct FoxMeleeAttackGoal {
    inner: crate::goals::attacks::MeleeAttackGoal,
}

impl FoxMeleeAttackGoal {
    pub fn new() -> Self {
        Self { inner: crate::goals::attacks::MeleeAttackGoal::new(1.2, true) }
    }
}

impl Default for FoxMeleeAttackGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for FoxMeleeAttackGoal {
    /// `FoxMeleeAttackGoal.canUse` (`Fox`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let v = view(ctx);
        if v.sitting || v.sleeping || v.crouching || v.faceplanted {
            return false;
        }
        self.inner.can_use(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }

    fn is_interruptable(&self) -> bool {
        self.inner.is_interruptable()
    }

    /// `FoxMeleeAttackGoal.start` (`Fox`): `setIsInterested(false)`, then `super.start()`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::FoxSetFlag { flag: flag::INTERESTED, value: false });
        self.inner.start(ctx);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    fn requires_update_every_tick(&self) -> bool {
        self.inner.requires_update_every_tick()
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `Fox.FoxFollowParentGoal` (`Fox`), priority 8 (`Fox`): a `FollowParentGoal` that a
/// defending fox neither starts (`canUse`) nor continues (`canContinueToUse`).
pub struct FoxFollowParentGoal {
    inner: crate::goals::misc::FollowParentGoal,
}

impl FoxFollowParentGoal {
    pub fn new(speed_modifier: f64) -> Self {
        Self { inner: crate::goals::misc::FollowParentGoal::new(speed_modifier) }
    }
}

impl Goal for FoxFollowParentGoal {
    /// `FoxFollowParentGoal.canUse` (`Fox`): `!isDefending() && super.canUse()`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !view(ctx).defending && self.inner.can_use(ctx)
    }

    /// `FoxFollowParentGoal.canContinueToUse` (`Fox`): `!isDefending() && super.canContinueToUse()`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !view(ctx).defending && self.inner.can_continue_to_use(ctx)
    }

    fn is_interruptable(&self) -> bool {
        self.inner.is_interruptable()
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    fn requires_update_every_tick(&self) -> bool {
        self.inner.requires_update_every_tick()
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `Fox.FoxPanicGoal` (`Fox`), priority 2 (`Fox`): a `PanicGoal` whose `shouldPanic` is
/// `!isDefending() && super.shouldPanic()`. `PanicGoal.canUse` starts with `shouldPanic`, so the gate is on `can_use`.
pub struct FoxPanicGoal {
    inner: crate::goals::stroll::PanicGoal,
}

impl FoxPanicGoal {
    pub fn new(speed_modifier: f64) -> Self {
        Self { inner: crate::goals::stroll::PanicGoal::new(speed_modifier) }
    }
}

impl Goal for FoxPanicGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !view(ctx).defending && self.inner.can_use(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }

    fn is_interruptable(&self) -> bool {
        self.inner.is_interruptable()
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    fn requires_update_every_tick(&self) -> bool {
        self.inner.requires_update_every_tick()
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }

    fn is_panic_goal(&self) -> bool {
        self.inner.is_panic_goal()
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `Fox.FoxBreedGoal` (`Fox`), priority 3 (`Fox`): a `BreedGoal` whose `start` clears the states
/// of both the fox and its partner (`clearStates`, `Fox`) before the breeding walk.
pub struct FoxBreedGoal {
    inner: crate::goals::misc::BreedGoal,
}

impl FoxBreedGoal {
    pub fn new(speed_modifier: f64) -> Self {
        Self { inner: crate::goals::misc::BreedGoal::new(speed_modifier) }
    }
}

impl Goal for FoxBreedGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_use(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }

    fn is_interruptable(&self) -> bool {
        self.inner.is_interruptable()
    }

    /// `FoxBreedGoal.start` (`Fox`): `clearStates()` on the animal and the partner, then `super.start()`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::FoxClearStates);
        if let Some(partner) = self.inner.partner_id() {
            ctx.actions.push(AiAction::FoxClearStatesOf { eid: partner });
        }
        self.inner.start(ctx);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    fn requires_update_every_tick(&self) -> bool {
        self.inner.requires_update_every_tick()
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}

/// `Fox.FoxStrollThroughVillageGoal` (`Fox`), priority 9 (`Fox`): a `StrollThroughVillageGoal`
/// that clears the fox's states on start (`clearStates`, `Fox`), and runs only while `canFoxMove()`
/// holds: not sleeping, not sitting, not defending, no target. The search radius is unused in vanilla.
pub struct FoxStrollThroughVillageGoal {
    inner: crate::goals::stroll::StrollThroughVillageGoal,
}

impl FoxStrollThroughVillageGoal {
    pub fn new(_search_radius: i32, interval: i32) -> Self {
        Self { inner: crate::goals::stroll::StrollThroughVillageGoal::new(interval) }
    }
}

/// `Fox.FoxStrollThroughVillageGoal.canFoxMove` (`Fox`).
fn can_fox_move(ctx: &mut GoalCtx<'_>) -> bool {
    let v = view(ctx);
    !v.sleeping && !v.sitting && !v.defending && ctx.target().is_none()
}

impl Goal for FoxStrollThroughVillageGoal {
    /// `FoxStrollThroughVillageGoal.canUse` (`Fox`): `super.canUse() && canFoxMove()`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_use(ctx) && can_fox_move(ctx)
    }

    /// `FoxStrollThroughVillageGoal.canContinueToUse` (`Fox`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx) && can_fox_move(ctx)
    }

    fn is_interruptable(&self) -> bool {
        self.inner.is_interruptable()
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::FoxClearStates);
        self.inner.start(ctx);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    fn requires_update_every_tick(&self) -> bool {
        self.inner.requires_update_every_tick()
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }
}
