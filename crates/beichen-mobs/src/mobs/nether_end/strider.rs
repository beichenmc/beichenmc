//! Strider hooks (`Strider`, 26.1.2).
//!
//! - [`register_goals`] — `Strider.registerGoals` (`Strider`),
//!   including the custom [`StriderGoToLavaGoal`]
//!   (`Strider`);
//! - [`pre_tick`] — the `Strider.tick` suffocation half
//!   (`Strider`), called before the shared AI step;
//! - [`post_travel`] — `Strider.tick`'s `floatStrider`
//!   (`Strider`), called after the shared `travel` move.
//!   (`isSensitiveToWater`'s drown damage lives in the shared
//!   `water_sensitivity` step, `LivingEntity`.)
//!
//! Divergences:
//! - `Strider.tick`'s ambient/retreat sound rolls (`Strider`)
//!   need `isBeingTempted()` — the `TemptGoal`'s `is_running` lives inside
//!   the goal instance and the goal runtime does not expose per-goal running
//!   state — so they are not ported.
//! - `onWarmStrider` (`Strider`: riding a non-suffocating strider)
//!   is always `false`: saddle/riding is out of scope.
//! - `isOnFire()` (`Strider`) needs no arm: the vanilla
//!   `EntityType` registers the strider `.fireImmune()` (26.1.2), so the
//!   shared fire path already clears `remaining_fire_ticks` for it
//!   (`gameplay/entities.rs`), and the `PathMob::is_on_fire` snapshot
//!   (`remaining_fire_ticks > 0`) stays false.

use mc_ai::goals::{
    BreedGoal, FollowParentGoal, LookAtPlayerGoal, MoveToBlockGoal, PanicGoal,
    RandomLookAroundGoal, RandomStrollGoal, TargetKind, TemptGoal,
};
use mc_ai::mth::at_bottom_center;
use mc_ai::pathfinder::{PathComputationType, PathType};
use mc_ai::{Flag, Flags, Goal, GoalCtx, MobWorld, PathMob};
use mc_data::item::Item;
use mc_data::math::{Aabb, BlockPos, Vec3};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::{EntData, PhysicsWorld};

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `i -> i.is(ItemTags.STRIDER_TEMPT_ITEMS)` (`Strider`).
fn strider_tempt_item(item: Item) -> bool {
    item.0 != 0 && mc_data::tags::item_contains("strider_tempt_items", item.0)
}

/// `Strider.registerGoals` (`Strider`).
pub fn register_goals(mob: &mut MobData) {
    // `Strider` constructor: striders walk across lava and fire with zero
    // pathfinding malus while treating water as impassable.
    mob.ai.state.can_stand_on_fluid = true;
    mob.ai.state.set_pathfinding_malus(PathType::Water, -1.0);
    mob.ai.state.set_pathfinding_malus(PathType::Lava, 0.0);
    mob.ai.state.set_pathfinding_malus(PathType::FireInNeighbor, 0.0);
    mob.ai.state.set_pathfinding_malus(PathType::Fire, 0.0);
    let goals = &mut mob.ai.goals;
    goals.add_goal(1, Box::new(PanicGoal::new(1.65)));
    goals.add_goal(2, Box::new(BreedGoal::new(1.0)));
    goals.add_goal(3, Box::new(TemptGoal::new(1.4, strider_tempt_item, false)));
    goals.add_goal(4, Box::new(StriderGoToLavaGoal::new(1.0)));
    goals.add_goal(5, Box::new(FollowParentGoal::new(1.0)));
    // `new RandomStrollGoal(this, 1.0, 60)` — the 3-arg ctor defaults
    // `checkNoActionTime` to true (`RandomStrollGoal`).
    goals.add_goal(7, Box::new(RandomStrollGoal::new(1.0, 60, true)));
    // `new LookAtPlayerGoal(this, Player.class, 8.0F)`.
    goals.add_goal(8, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));
    // `new LookAtPlayerGoal(this, Strider.class, 8.0F)` — the port keys
    // the entity class on the `EntityType` protocol id.
    goals.add_goal(
        9,
        Box::new(LookAtPlayerGoal::with_probability(
            TargetKind::TypeId(type_id("minecraft:strider")),
            8.0,
            LookAtPlayerGoal::DEFAULT_PROBABILITY,
            false,
        )),
    );
}

/// `Strider.StriderGoToLavaGoal` (`Strider`) — a
/// `MoveToBlockGoal(strider, speedModifier, 8, 2)` whose target is lava with
/// a land-pathfindable block above, and which only runs while the strider is
/// not in lava.
///
/// `mc_ai`'s [`MoveToBlockGoal`] exposes the `base_*` helpers with
/// caller-supplied target validators but no overridable
/// `shouldRecalculatePath`, so this goal composes the base struct and
/// re-implements the two overridden pieces (`getMoveToTarget` = the block
/// itself, `% 20` path recalculation) over its public fields.
struct StriderGoToLavaGoal {
    inner: MoveToBlockGoal,
}

impl StriderGoToLavaGoal {
    fn new(speed_modifier: f64) -> Self {
        // `super(strider, speedModifier, 8, 2)`.
        Self { inner: MoveToBlockGoal::new(speed_modifier, 8, 2) }
    }

    /// `StriderGoToLavaGoal.isValidTarget` (`Strider`):
    /// `state.is(Blocks.LAVA) && state.above().isPathfindable(LAND)`.
    fn is_valid_target(world: &dyn MobWorld, pos: BlockPos) -> bool {
        world.block_state(pos).block().name() == "minecraft:lava"
            && world.is_pathfindable(BlockPos::new(pos.x, pos.y + 1, pos.z), PathComputationType::Land)
    }

    /// `!this.strider.isInLava()` — the shared gate of `canUse` /
    /// `canContinueToUse` (`Strider`).
    fn not_in_lava(mob: &PathMob) -> bool {
        !mob.in_lava
    }
}

impl Goal for StriderGoToLavaGoal {
    /// `StriderGoToLavaGoal.canUse` (`Strider`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if !Self::not_in_lava(ctx.mob) {
            return false;
        }
        self.inner.base_can_use(ctx, |ctx, pos| Self::is_valid_target(ctx.world, pos))
    }

    /// `StriderGoToLavaGoal.canContinueToUse` (`Strider`).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if !Self::not_in_lava(ctx.mob) {
            return false;
        }
        self.inner
            .base_can_continue_to_use(ctx, |ctx, pos| Self::is_valid_target(ctx.world, pos))
    }

    /// `MoveToBlockGoal.start` (`MoveToBlockGoal`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.base_start(ctx);
    }

    /// `MoveToBlockGoal.tick` (`MoveToBlockGoal`) with
    /// `StriderGoToLavaGoal.getMoveToTarget` = `blockPos` (not
    /// `blockPos.above()`) and `shouldRecalculatePath` = `tryTicks % 20 == 0`
    /// (`Strider, 496-499`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let target = self.inner.block_pos;
        let distance_sqr =
            ctx.mob
                .distance_to_sqr_vec(at_bottom_center(target.x, target.y, target.z));
        if distance_sqr >= self.inner.accepted_distance() * self.inner.accepted_distance() {
            self.inner.try_ticks += 1;
            if self.inner.try_ticks % 20 == 0 {
                ctx.nav.move_to_xyz(
                    ctx.world,
                    ctx.mob,
                    target.x as f64 + 0.5,
                    target.y as f64,
                    target.z as f64 + 0.5,
                    self.inner.speed_modifier,
                );
            }
        } else {
            self.inner.try_ticks -= 1;
        }
    }

    /// `MoveToBlockGoal.stop` (`MoveToBlockGoal`).
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
    }

    /// `MoveToBlockGoal.requiresUpdateEveryTick` (`MoveToBlockGoal`).
    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `MoveToBlockGoal.getFlags` = `EnumSet.of(MOVE, JUMP)`.
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Jump])
    }
}

/// The entity's box at its current position (store keeps physics centres).
fn mob_aabb(pos: Vec3, w: f32, h: f32) -> Aabb {
    let hw = w as f64 / 2.0;
    let hh = h as f64 / 2.0;
    Aabb::new(pos.x - hw, pos.y - hh, pos.z - hw, pos.x + hw, pos.y + hh, pos.z + hw)
}

/// `Strider.tick`'s server half (`Strider`), run from
/// `mobs/mod.rs::pre_tick` (vanilla `Strider.tick` calls `setSuffocating`
/// before `super.tick()` — i.e. before the AI step and `travel`).
///
/// ```java
/// if (!this.isNoAi()) {
///    BlockState stateInside = this.level().getBlockState(this.blockPosition());
///    BlockState stateOn = this.getBlockStateOnLegacy();
///    boolean inWarmBlocks = stateInside.is(BlockTags.STRIDER_WARM_BLOCKS)
///       || stateOn.is(BlockTags.STRIDER_WARM_BLOCKS)
///       || this.getFluidHeight(FluidTags.LAVA) > 0.0;
///    boolean onWarmStrider = this.getVehicle() instanceof Strider strider && !strider.isSuffocating();
///    this.setSuffocating(!inWarmBlocks && !onWarmStrider);
/// }
/// ```
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((level, pos, w, h, no_ai)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let (w, h) = mob.dims();
        Some((e.level, e.pos, w, h, mob.no_ai))
    }) else {
        return;
    };
    if no_ai {
        return;
    }
    // `onWarmStrider` (`Strider`): this strider rides another strider that is not
    // suffocating (`getVehicle() instanceof Strider strider && !strider.isSuffocating()`).
    let on_warm_strider = beichen_gameplay_world::passengers::vehicle_of(server, eid).is_some_and(|v| {
        server.entity_of(v).is_some_and(|ve| {
            matches!(&ve.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Strider { suffocating: false, .. }))
        })
    });

    let suffocating = {
        let world = &server.level(level).world;
        let feet = Vec3::new(pos.x, pos.y - h as f64 / 2.0, pos.z);
        // `this.blockPosition()` — the block the feet are in.
        let block_pos = BlockPos::new(
            feet.x.floor() as i32,
            feet.y.floor() as i32,
            feet.z.floor() as i32,
        );
        // `getBlockStateOnLegacy()` = `getOnPos(0.2F)` (`Entity`
        // →): `floor(y - 0.2F)`.
        let on_pos = BlockPos::new(
            feet.x.floor() as i32,
            (feet.y - 0.20000000298023224).floor() as i32,
            feet.z.floor() as i32,
        );
        // `getFluidHeight(FluidTags.LAVA) > 0.0` — the lava surface over the
        // entity's box (`EntityFluidInteraction.getFluidHeight`).
        let getter = PhysicsWorld { world };
        let lava_height = mc_physics::fluid::fluid_height(
            mob_aabb(pos, w, h),
            &getter,
            mc_physics::FluidKind::Lava,
        );
        let in_warm_blocks = world.block_state(block_pos).is_in_tag("strider_warm_blocks")
            || world.block_state(on_pos).is_in_tag("strider_warm_blocks")
            || lava_height > 0.0;
        !in_warm_blocks && !on_warm_strider
    };
    set_suffocating(server, eid, suffocating);
}

/// `Strider.setSuffocating` (`Strider`): the synched
/// `DATA_SUFFOCATING` write (metadata 19) plus the transient
/// `suffocating` `MOVEMENT_SPEED` modifier
/// (`-0.34`, `ADD_MULTIPLIED_BASE`, `Strider`).
///
/// The port's `MobVariant::Strider` carries the flag, so only a value change
/// writes metadata (`SynchedEntityData.set` semantics), while the attribute
/// update runs on every call exactly like vanilla's (both modifier calls are
/// idempotent).
fn set_suffocating(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let changed;
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let beichen_player::entity::living::MobVariant::Strider { suffocating, .. } = &mut mob.variant else {
            return;
        };
        changed = *suffocating != value;
        *suffocating = value;
        // `attribute.addOrUpdateTransientModifier` / `removeModifier`
        // (`Strider`) run on every call, not only on a flag
        // change; both are idempotent (the map only marks itself dirty
        // when the modifier set actually changes). `mc_rules::attributes`
        // carries the transient modifier list, so the real −0.34
        // `ADD_MULTIPLIED_BASE` penalty applies.
        use mc_rules::attributes as attr;
        let speed = mob.living.attributes.ensure(&attr::MOVEMENT_SPEED);
        if value {
            speed.add_or_update_transient_modifier(attr::AttributeModifier {
                id: "minecraft:suffocating".into(),
                amount: -0.3400000035762787,
                operation: attr::ModifierOp::AddMultipliedBase,
            });
        } else {
            speed.remove_modifier("minecraft:suffocating");
        }
    }
    // `entityData.set(DATA_SUFFOCATING, flag)` — metadata 19
    // (`Strider`); the port pushes only on a value change
    // (`SynchedEntityData.set` semantics).
    if changed {
        if let Some(e) = server.entity_of_mut(eid) {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                19,
                mc_protocol::metadata::EntityDataValue::Boolean(value),
            ));
        }
    }
}

/// `Strider.tick`'s epilogue half, run from `mobs/mod.rs::post_travel` after
/// the shared `travel` move:
///
/// - `floatStrider` (`Strider`, called after
///   `super.tick()`): while in lava, an entity whose bottom is above the
///   lava's `getLiquidCollisionShape` top (`Block.column(16, 0, 8)` →
///   `y + 0.5 - 1e-5`) with no lava above is put on ground; otherwise its
///   velocity is damped (`*0.5`) and lifted (`+0.05`);
/// The strider's `isSensitiveToWater` (`Strider`) drown damage is not
/// here: vanilla has one site for it, the tail of `LivingEntity.aiStep`
/// (`LivingEntity`), run by [`super::water_sensitivity`] for
/// every sensitive species.
pub fn post_travel(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((level, pos, w, h)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let (w, h) = mob.dims();
        Some((e.level, e.pos, w, h))
    }) else {
        return;
    };

    // `if (this.isInLava())` — the fluid tracker's lava contact
    // (`Entity`).
    let in_lava = {
        let world = &server.level(level).world;
        mc_physics::is_in_lava(mob_aabb(pos, w, h), &PhysicsWorld { world })
    };
    if in_lava {
        let feet_y = pos.y - h as f64 / 2.0;
        let block_pos = BlockPos::new(
            pos.x.floor() as i32,
            feet_y.floor() as i32,
            pos.z.floor() as i32,
        );
        // `context.isAbove(this.getLiquidCollisionShape(), this.blockPosition(), true)`
        // — the strider's liquid shape is `Block.column(16, 0, 8)` (top at
        // 0.5), so `isAbove` is `entityBottom > pos.y + 0.5 - 1e-5`
        // (`EntityCollisionContext`).
        let above = feet_y > block_pos.y as f64 + 0.5 - 9.999999747378752E-6;
        // `!level.getFluidState(pos.above()).is(FluidTags.LAVA)`.
        let above_is_lava = {
            let world = &server.level(level).world;
            let p = world
                .block_state(BlockPos::new(block_pos.x, block_pos.y + 1, block_pos.z))
                .physics();
            p.fluid_type == beichen_world::fluid::FluidKind::LAVA.id()
        };
        if let Some(e) = server.entity_of_mut(eid) {
            if above && !above_is_lava {
                // `setOnGround(true)` — written straight onto the store
                // entity, the same field `travel` maintains; no metadata
                // carries `onGround`.
                e.on_ground = true;
            } else {
                // `setDeltaMovement(deltaMovement.scale(0.5).add(0, 0.05, 0))`.
                e.vel.x *= 0.5;
                e.vel.y = e.vel.y * 0.5 + 0.05;
                e.vel.z *= 0.5;
            }
        }
    }

}

/// `Strider.mobInteract` (`Strider`): the ride
/// branch, the saddle equip (`isEquippableInSlot(SADDLE)` →
/// `interactLivingEntity`), and the `STRIDER_EAT` sound for a
/// food item. `super.mobInteract` (`Monster` → `Mob`,
/// `Mob`) is `PASS` for the strider, so food is
/// never consumed here — only the sound plays.
pub fn mob_interact(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    hand: u8,
) -> crate::mobs::interact::InteractionResult {
    use crate::mobs::interact::{self, InteractionResult};
    let food = interact::held_is_in_tag(server, player_id, hand, "minecraft:strider_food");
    // `Strider`.
    if let Some(result) = crate::mobs::steer::try_mount(server, player_id, eid, food) {
        return result;
    }
    // `isEquippableInSlot(stack, SADDLE)` → `interactLivingEntity`
    // (`Strider`).
    let stack = interact::held_stack(server, player_id, hand);
    let equipped = match interact::mob_ref(server, eid) {
        Some(m) if m.age >= 0 && !m.living.dead && m.living.health > 0.0 => {
            m.living.equipment[beichen_player::entity::living::SLOT_SADDLE].is_empty()
        }
        _ => false,
    };
    if stack.item.name() == "minecraft:saddle" && equipped {
        if let Some(m) = interact::mob_mut(server, eid) {
            interact::equip_slot_one(m, beichen_player::entity::living::SLOT_SADDLE, stack);
        }
        // The saddle slot (7) must reach the client, or it never treats the
        // strider as steerable and sends no `MoveVehicle`.
        crate::mobs::broadcast_mob_equipment(server, eid);
        interact::use_player_item(server, player_id, hand);
        interact::play_mob_sound_default(server, eid, "minecraft:entity.strider.saddle");
        return InteractionResult::Success;
    }
    // `if (hasFood && !isSilent()) playSound(STRIDER_EAT)`
    // (`Strider`).
    if food {
        interact::play_mob_sound_default(server, eid, "minecraft:entity.strider.eat");
    }
    InteractionResult::Pass
}
