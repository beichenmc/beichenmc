//! `LlamaFollowCaravanGoal` — `LlamaFollowCaravanGoal`.
//!
//! A leashed or caravanning llama pulls a free llama into a chain: `canUse` joins the
//! nearest llama that is in a caravan without a tail, else the nearest leashed llama
//! without a tail, provided the chain's head is leashed (`firstIsLeashed`). `tick`
//! trails the head at two blocks. Caravan links are two-sided: the goal sets the acting
//! llama's head, and [`AiAction::LlamaJoinCaravan`] / [`AiAction::LlamaLeaveCaravan`]
//! set the other side's tail.

use crate::action::AiAction;
use crate::goal::{reduced_tick_delay, Flag, Flags, Goal, GoalCtx};
use crate::world::MobWorld;

pub struct LlamaFollowCaravanGoal {
    speed_modifier: f64,
    dist_check_counter: i32,
}

impl LlamaFollowCaravanGoal {
    /// `new LlamaFollowCaravanGoal(this, 2.0999999046325684)` (`Llama`).
    pub fn new(speed_modifier: f64) -> Self {
        Self { speed_modifier, dist_check_counter: 0 }
    }
}

/// `firstIsLeashed(currentMob, counter)` (`LlamaFollowCaravanGoal:firstIsLeashed`),
/// given the current llama's caravan head. A head that is no longer in the world counts
/// as not leashed and has no head.
fn first_is_leashed(world: &dyn MobWorld, head: Option<i32>, counter: i32) -> bool {
    if counter > 8 {
        return false;
    }
    let Some(head) = head else { return false };
    let Some(view) = world.llama_caravan(head) else { return false };
    if view.leashed {
        return true;
    }
    first_is_leashed(world, view.head, counter + 1)
}

fn dist_sqr(a: mc_data::math::Vec3, b: mc_data::math::Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

impl Goal for LlamaFollowCaravanGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.is_leashed || ctx.mob.llama_caravan_head.is_some() {
            return false;
        }
        // `getEntities(this, getBoundingBox().inflate(9, 4, 9))` (`LlamaFollowCaravanGoal`): the llama's own box
        // grown by 9 on x and z and 4 on y, so it is centred on the box (half the height above the feet), not on the feet.
        let half_w = ctx.mob.bb_width as f64 / 2.0;
        let half_h = ctx.mob.bb_height as f64 / 2.0;
        let box_centre = mc_data::math::Vec3::new(ctx.mob.pos.x, ctx.mob.pos.y + half_h, ctx.mob.pos.z);
        let llamas: Vec<_> = ctx
            .world
            .entities_in_box(box_centre, 9.0 + half_w, 4.0 + half_h, 9.0 + half_w)
            .into_iter()
            .filter(|e| e.type_name == "minecraft:llama" || e.type_name == "minecraft:trader_llama")
            .collect();
        let mut closest: Option<(i32, f64, bool)> = None;
        // First pass: a caravanning llama without a tail (`inCaravan() && !hasCaravanTail()`).
        for cand in &llamas {
            let Some(view) = ctx.world.llama_caravan(cand.id) else { continue };
            if view.head.is_some() && !view.has_tail {
                let d = dist_sqr(ctx.mob.pos, cand.pos);
                if closest.is_none_or(|(_, best, _)| d <= best) {
                    closest = Some((cand.id, d, view.leashed));
                }
            }
        }
        // Second pass: a leashed llama without a tail.
        if closest.is_none() {
            for cand in &llamas {
                let Some(view) = ctx.world.llama_caravan(cand.id) else { continue };
                if view.leashed && !view.has_tail {
                    let d = dist_sqr(ctx.mob.pos, cand.pos);
                    if closest.is_none_or(|(_, best, _)| d <= best) {
                        closest = Some((cand.id, d, view.leashed));
                    }
                }
            }
        }
        let Some((head, dist, leashed)) = closest else { return false };
        if dist < 4.0 {
            return false;
        }
        if !leashed && !first_is_leashed(ctx.world, ctx.world.llama_caravan(head).and_then(|v| v.head), 1) {
            return false;
        }
        // `Llama.joinCaravan(closest)` (`Llama`).
        ctx.mob.llama_caravan_head = Some(head);
        ctx.actions.push(AiAction::LlamaJoinCaravan { head });
        true
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(head) = ctx.mob.llama_caravan_head else { return false };
        let head_alive_pos = ctx.world.entity_ref(head).filter(|e| e.is_alive).map(|e| e.pos);
        let Some(head_pos) = head_alive_pos else { return false };
        // `firstIsLeashed(this.llama, 0)`: the chain from this llama's head must reach a leashed llama.
        if !first_is_leashed(ctx.world, Some(head), 0) {
            return false;
        }
        let dist = dist_sqr(ctx.mob.pos, head_pos);
        if dist > 676.0 {
            if self.speed_modifier <= 3.0 {
                self.speed_modifier *= 1.2;
                self.dist_check_counter = reduced_tick_delay(40);
                return true;
            }
            if self.dist_check_counter == 0 {
                return false;
            }
        }
        if self.dist_check_counter > 0 {
            self.dist_check_counter -= 1;
        }
        true
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        // `Llama.leaveCaravan()` (`Llama`).
        if let Some(head) = ctx.mob.llama_caravan_head.take() {
            ctx.actions.push(AiAction::LlamaLeaveCaravan { head });
        }
        self.speed_modifier = 2.1;
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(head) = ctx.mob.llama_caravan_head else { return };
        if ctx.mob.leashed_to_knot {
            return;
        }
        let Some(follows) = ctx.world.entity_ref(head) else { return };
        let (fx, fy, fz) = (
            follows.pos.x - ctx.mob.pos.x,
            follows.pos.y - ctx.mob.pos.y,
            follows.pos.z - ctx.mob.pos.z,
        );
        let len = (fx * fx + fy * fy + fz * fz).sqrt();
        let distance_to = len;
        // `delta = (follows - this).normalize().scale(max(distanceTo - 2, 0))`.
        let scale = (distance_to - 2.0).max(0.0);
        let (dx, dy, dz) = if len < 1.0E-4 {
            (0.0, 0.0, 0.0)
        } else {
            (fx / len * scale, fy / len * scale, fz / len * scale)
        };
        let (x, y, z) = (ctx.mob.pos.x + dx, ctx.mob.pos.y + dy, ctx.mob.pos.z + dz);
        ctx.nav.move_to_xyz(ctx.world, ctx.mob, x, y, z, self.speed_modifier);
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}
