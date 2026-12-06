//! `EatBlockGoal` — `EatBlockGoal`.
//!
//! The sheep grass eater: every `adjustedTickDelay(isBaby ? 50 : 1000)` rolls
//! one attempt, starts only when the mob stands on an
//! `#minecraft:edible_for_sheep` block (or on a grass block), runs the 40-tick
//! eat animation and — 4 ticks before the end — destroys/converts the block
//! and calls `Mob.ate()` (`EatBlockGoal`).

use mc_data::block::Block;
use mc_data::math::BlockPos;

use crate::action::AiAction;
use crate::goal::{Flag, Flags, Goal, GoalCtx};

/// `BlockTags.EDIBLE_FOR_SHEEP` resource name.
pub const EDIBLE_FOR_SHEEP: &str = "minecraft:edible_for_sheep";

/// `EatBlockGoal` — `EatBlockGoal`.
pub struct EatBlockGoal {
    eat_animation_ticks: i32,
}

impl EatBlockGoal {
    /// `EAT_ANIMATION_TICKS` — `EatBlockGoal`.
    pub const EAT_ANIMATION_TICKS: i32 = 40;

    pub fn new() -> Self {
        Self { eat_animation_ticks: 0 }
    }

    /// `getEatAnimationTick` — `EatBlockGoal`.
    pub fn get_eat_animation_tick(&self) -> i32 {
        self.eat_animation_ticks
    }

    /// `IS_EDIBLE` — `EatBlockGoal`.
    fn is_edible(ctx: &GoalCtx<'_>, pos: BlockPos) -> bool {
        ctx.world.block_state(pos).is_in_tag(EDIBLE_FOR_SHEEP)
    }

    /// `this.level.getBlockState(pos.below()).is(Blocks.GRASS_BLOCK)`.
    fn below_is_grass(ctx: &GoalCtx<'_>, pos: BlockPos) -> bool {
        let grass = match Block::from_name("minecraft:grass_block") {
            Some(b) => b,
            None => return false,
        };
        ctx.world
            .block_state(BlockPos::new(pos.x, pos.y - 1, pos.z))
            .block()
            == grass
    }
}

impl Default for EatBlockGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for EatBlockGoal {
    /// `EatBlockGoal.canUse` — `EatBlockGoal`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let roll = if ctx.mob.is_baby { 50 } else { 1000 };
        if ctx.random.next_int(roll) != 0 {
            return false;
        }
        let pos = ctx.mob.block_position();
        Self::is_edible(ctx, pos) || Self::below_is_grass(ctx, pos)
    }

    /// `EatBlockGoal.start` — `EatBlockGoal`: 40-tick animation,
    /// entity event 10, navigation stop.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.eat_animation_ticks = self.adjusted_tick_delay(Self::EAT_ANIMATION_TICKS);
        ctx.actions.push(AiAction::EntityEvent(mc_data::entity_event::EAT_GRASS));
        ctx.nav.stop();
    }

    /// `EatBlockGoal.stop` — `EatBlockGoal`.
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.eat_animation_ticks = 0;
    }

    /// `EatBlockGoal.canContinueToUse` — `EatBlockGoal`.
    fn can_continue_to_use(&mut self, _ctx: &mut GoalCtx<'_>) -> bool {
        self.eat_animation_ticks > 0
    }

    /// `EatBlockGoal.tick` — `EatBlockGoal`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.eat_animation_ticks = (self.eat_animation_ticks - 1).max(0);
        if self.eat_animation_ticks == self.adjusted_tick_delay(4) {
            let pos = ctx.mob.block_position();
            if Self::is_edible(ctx, pos) {
                // `level.destroyBlock(pos, false)` under MOB_GRIEFING, then
                // `mob.ate()` (Sheep.eatBlock regrows the wool).
                ctx.actions.push(AiAction::EatBlock { pos, grass_to_dirt: false });
            } else if Self::below_is_grass(ctx, pos) {
                // `level.levelEvent(2001, below, grass) + setBlock(dirt)`
                // under MOB_GRIEFING, then `mob.ate()`.
                ctx.actions.push(AiAction::EatBlock {
                    pos: BlockPos::new(pos.x, pos.y - 1, pos.z),
                    grass_to_dirt: true,
                });
            }
        }
    }

    /// `EatBlockGoal` constructor — `EnumSet.of(MOVE, LOOK, JUMP)`.
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look, Flag::Jump])
    }
}
