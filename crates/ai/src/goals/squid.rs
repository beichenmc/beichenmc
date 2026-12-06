//! Squid goals: `SquidRandomMovementGoal` (`Squid`, priority 0) and
//! `SquidFleeGoal` (`Squid`, priority 1), `Squid`.
//!
//! Both goals write `Squid.movementVector` through [`PathMob::squid_movement_vector`]; the
//! server reads it back in the squid's tail (`Squid.aiStep`, `Squid`).

use mc_data::math::{BlockPos, Vec3};
use mc_worldgen::mth::{cos, sin};

use crate::goal::{reduced_tick_delay, Goal, GoalCtx};
use crate::mth::floor_f64;

/// `Squid.hasMovementVector` (`Squid`): `lengthSqr() > 9.999999747378752E-6`.
pub(crate) fn has_movement_vector(v: Vec3) -> bool {
    v.x * v.x + v.y * v.y + v.z * v.z > 9.999999747378752E-6
}

/// `Squid.SquidRandomMovementGoal` (`Squid`). `canUse` is always true
/// so it runs for the whole life of the squid.
#[derive(Default)]
pub struct SquidRandomMovementGoal;

impl SquidRandomMovementGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for SquidRandomMovementGoal {
    fn can_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        true
    }

    /// `SquidRandomMovementGoal.tick` (`Squid`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let no_action_time = ctx.mob.no_action_time;
        if no_action_time > 100 {
            ctx.mob.squid_movement_vector = Vec3::ZERO;
        } else if ctx.random.next_int(reduced_tick_delay(50)) == 0
            || !ctx.mob.in_water
            || !has_movement_vector(ctx.mob.squid_movement_vector)
        {
            // `Mth.cos(angle) * 0.2F`, `-0.1F + nextFloat() * 0.2F`, `Mth.sin(angle) * 0.2F`
            // (`Squid`), argument order as vanilla's `new Vec3(...)`.
            let angle = ctx.random.next_float() * 6.2831855_f32;
            let x = cos(angle as f64) * 0.2_f32;
            let y = -0.1_f32 + ctx.random.next_float() * 0.2_f32;
            let z = sin(angle as f64) * 0.2_f32;
            ctx.mob.squid_movement_vector = Vec3::new(x as f64, y as f64, z as f64);
        }
    }
}

/// `Squid.SquidFleeGoal` (`Squid`).
#[derive(Default)]
pub struct SquidFleeGoal {
    /// `fleeTicks` (`Squid`), reset in `start`.
    flee_ticks: i32,
}

impl SquidFleeGoal {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Goal for SquidFleeGoal {
    /// `SquidFleeGoal.canUse` (`Squid`): in water with a last attacker
    /// closer than 10 blocks (`distanceToSqr < 100`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(attacker) = ctx.mob.last_hurt_by_mob else {
            return false;
        };
        if !ctx.mob.in_water {
            return false;
        }
        let attacker = ctx.live(&attacker);
        ctx.mob.distance_to_sqr_xyz(attacker.pos.x, attacker.pos.y, attacker.pos.z) < 100.0
    }

    /// `SquidFleeGoal.start` (`Squid`).
    fn start(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.flee_ticks = 0;
    }

    /// `requiresUpdateEveryTick` (`Squid`).
    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `SquidFleeGoal.tick` (`Squid`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.flee_ticks += 1;
        let Some(attacker) = ctx.mob.last_hurt_by_mob else {
            return;
        };
        let attacker = ctx.live(&attacker);
        let sq = ctx.mob.pos;
        // `fleeTo = squid - lastHurtByMob` (`Squid`).
        let mut flee_to = Vec3::new(
            sq.x - attacker.pos.x,
            sq.y - attacker.pos.y,
            sq.z - attacker.pos.z,
        );
        let probe = BlockPos::new(
            floor_f64(sq.x + flee_to.x),
            floor_f64(sq.y + flee_to.y),
            floor_f64(sq.z + flee_to.z),
        );
        let is_water = ctx.world.is_water(probe);
        let is_air = ctx.world.is_air(probe);
        if is_water || is_air {
            let length = (flee_to.x * flee_to.x + flee_to.y * flee_to.y + flee_to.z * flee_to.z)
                .sqrt();
            if length > 0.0 {
                // Vanilla calls `fleeTo.normalize();` (`Squid`) and discards the
                // result (`Vec3` is immutable), so the scale below applies to the raw
                // vector. Kept as is.
                let mut avoid_speed = 3.0;
                if length > 5.0 {
                    avoid_speed -= (length - 5.0) / 5.0;
                }
                if avoid_speed > 0.0 {
                    flee_to = Vec3::new(
                        flee_to.x * avoid_speed,
                        flee_to.y * avoid_speed,
                        flee_to.z * avoid_speed,
                    );
                }
            }
            if is_air {
                // `fleeTo.subtract(0.0, fleeTo.y, 0.0)` (`Squid`): Y becomes 0.
                flee_to = Vec3::new(flee_to.x, 0.0, flee_to.z);
            }
            ctx.mob.squid_movement_vector = Vec3::new(
                flee_to.x / 20.0,
                flee_to.y / 20.0,
                flee_to.z / 20.0,
            );
        }
        // `if (fleeTicks % 10 == 5) level().addParticle(BUBBLE, ...)` (`Squid`):
        // `Level.addParticle` is empty on the server (`Level`), so nothing is sent.
    }
}
