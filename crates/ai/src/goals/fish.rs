//! Pufferfish goal: `Pufferfish.PufferfishPuffGoal` (`Pufferfish`, priority 1 at
//! `Pufferfish`), and the `SCARY_MOB` selector the goal and the sting share
//! (`Pufferfish`).

use mc_data::math::Aabb;

use crate::goal::{Goal, GoalCtx};
use crate::targeting::TargetingConditions;
use crate::world::{entity_box, EntityRef};

/// `EntityTypeTags.NOT_SCARY_FOR_PUFFERFISH` (`minecraft:not_scary_for_pufferfish`).
const NOT_SCARY_FOR_PUFFERFISH: &str = "minecraft:not_scary_for_pufferfish";

/// `Pufferfish.SCARY_MOB` (`Pufferfish`) for a non-player target of entity type
/// `type_id`: scary unless the type is in `#not_scary_for_pufferfish`.
pub fn type_is_scary_for_pufferfish(type_id: u16) -> bool {
    !mc_data::tags::contains("minecraft:entity_type", NOT_SCARY_FOR_PUFFERFISH, type_id)
}

/// `Pufferfish.SCARY_MOB` (`Pufferfish`): a creative player is never scary, any
/// other target is scary unless its type is in `#not_scary_for_pufferfish`.
pub fn pufferfish_scary(target: &EntityRef) -> bool {
    if target.is_player && target.is_creative {
        return false;
    }
    type_is_scary_for_pufferfish(target.type_id)
}

/// `Pufferfish.TARGETING_CONDITIONS` (`Pufferfish`): `forNonCombat()`,
/// `ignoreInvisibilityTesting()`, `ignoreLineOfSight()` and the `SCARY_MOB` selector.
pub fn pufferfish_targeting() -> TargetingConditions {
    let mut cond = TargetingConditions::for_non_combat()
        .ignore_invisibility_testing()
        .ignore_line_of_sight();
    cond.selector = Some(pufferfish_scary);
    cond
}

/// `LivingEntity` test for a snapshot: players, and every entity type outside the `misc`
/// category (the mob categories; `EntityType` builders).
pub fn is_living_entity(e: &EntityRef) -> bool {
    e.is_player
        || mc_data::entity::EntityType::from_name(e.type_name)
            .is_some_and(|t| t.record().category != "misc")
}

/// `PufferfishPuffGoal` (`Pufferfish`): inflate while a scary living entity is
/// within the fish's box inflated by 2 blocks (`getBoundingBox().inflate(2.0)`).
#[derive(Default)]
pub struct PufferfishPuffGoal;

impl PufferfishPuffGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for PufferfishPuffGoal {
    /// `PufferfishPuffGoal.canUse` (`Pufferfish`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let hw = f64::from(ctx.mob.bb_width) * 0.5;
        let h = f64::from(ctx.mob.bb_height);
        let (x, y, z) = (ctx.mob.pos.x, ctx.mob.pos.y, ctx.mob.pos.z);
        let search = Aabb::new(x - hw - 2.0, y - 2.0, z - hw - 2.0, x + hw + 2.0, y + h + 2.0, z + hw + 2.0);
        let range = (hw + 2.125) * std::f64::consts::SQRT_2 + h + 2.25;
        let cond = pufferfish_targeting();
        let fish = super::entity_ref_of(ctx);
        ctx.world
            .nearby_entities(ctx.mob.pos, range)
            .into_iter()
            .filter(|e| is_living_entity(e) && entity_box(e).intersects(&search))
            .any(|e| cond.test(Some(&fish), &e, false, true))
    }

    /// `PufferfishPuffGoal.start` (`Pufferfish`): `inflateCounter = 1`, `deflateTimer = 0`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.mob.pufferfish_inflate_counter = 1;
        ctx.mob.pufferfish_deflate_timer = 0;
    }

    /// `PufferfishPuffGoal.stop` (`Pufferfish`): `inflateCounter = 0`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.mob.pufferfish_inflate_counter = 0;
    }
}
